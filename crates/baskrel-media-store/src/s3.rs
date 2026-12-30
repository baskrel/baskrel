//! Sans-IO S3-compatible request builder and response parser signed with AWS SigV4.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use http::{Method, Request, Response, StatusCode, header};
use sha2::{Digest, Sha256};
use url::Url;

use crate::Error;
use crate::validate::{MediaDigest, ValidatedMedia};

type HmacSha256 = Hmac<Sha256>;

const SIGV4_ALGORITHM: &str = "AWS4-HMAC-SHA256";
const SIGV4_SERVICE: &str = "s3";
const SIGV4_TERMINATOR: &str = "aws4_request";
const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// S3-compatible object store configuration with redacted secret access key.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &safe_endpoint_origin(&self.endpoint))
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

fn safe_endpoint_origin(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(url)
            if matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none() =>
        {
            match (url.host_str(), url.port()) {
                (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
                (Some(host), None) => format!("{}://{host}", url.scheme()),
                _ => "<redacted>".to_string(),
            }
        }
        _ => "<redacted>".to_string(),
    }
}

/// Sans-IO AWS Signature Version 4 codec for content-addressed S3 objects.
#[derive(Clone)]
pub struct S3Codec {
    config: S3Config,
    endpoint: Url,
    host_header: String,
}

impl fmt::Debug for S3Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Codec")
            .field("config", &self.config)
            .field("endpoint", &"<redacted>")
            .finish()
    }
}

impl S3Codec {
    /// Validate `config` and initialize a sans-IO S3 codec.
    pub fn new(config: S3Config) -> Result<Self, Error> {
        validate_non_empty_token(&config.bucket)?;
        if config.bucket == "."
            || config.bucket == ".."
            || config
                .bucket
                .chars()
                .any(|c| matches!(c, '/' | '\\' | '?' | '#') || c.is_whitespace())
        {
            return Err(Error::InvalidPolicy);
        }
        validate_non_empty_token(&config.region)?;
        if !config
            .region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::InvalidPolicy);
        }
        validate_non_empty_token(&config.access_key_id)?;
        validate_non_empty_token(&config.secret_access_key)?;

        let endpoint = Url::parse(&config.endpoint).map_err(|_| Error::InvalidPolicy)?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::InvalidPolicy);
        }
        let host = endpoint.host_str().ok_or(Error::InvalidPolicy)?;
        let host_header = match endpoint.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };

        Ok(Self {
            config,
            endpoint,
            host_header,
        })
    }

    /// Borrow the validated S3 configuration.
    pub fn config(&self) -> &S3Config {
        &self.config
    }

    /// Build a signed `PUT` request uploading `media` to `sha256/<hh>/<64-hex>`.
    pub fn build_put(
        &self,
        media: &ValidatedMedia,
        amz_date: &str,
    ) -> Result<Request<Vec<u8>>, Error> {
        let payload_hash = media.digest().to_hex();
        self.build_signed_request(
            Method::PUT,
            media.digest(),
            amz_date,
            Some(media.media_type().mime_str()),
            &payload_hash,
            media.bytes().to_vec(),
        )
    }

    /// Build a signed `GET` request for the object identified by `digest`.
    pub fn build_get(
        &self,
        digest: MediaDigest,
        amz_date: &str,
    ) -> Result<Request<Vec<u8>>, Error> {
        self.build_signed_request(
            Method::GET,
            digest,
            amz_date,
            None,
            EMPTY_PAYLOAD_SHA256,
            Vec::new(),
        )
    }

    /// Build a signed `HEAD` request checking whether `digest` exists.
    pub fn build_head(
        &self,
        digest: MediaDigest,
        amz_date: &str,
    ) -> Result<Request<Vec<u8>>, Error> {
        self.build_signed_request(
            Method::HEAD,
            digest,
            amz_date,
            None,
            EMPTY_PAYLOAD_SHA256,
            Vec::new(),
        )
    }

    /// Build a signed `DELETE` request removing the object identified by `digest`.
    pub fn build_delete(
        &self,
        digest: MediaDigest,
        amz_date: &str,
    ) -> Result<Request<Vec<u8>>, Error> {
        self.build_signed_request(
            Method::DELETE,
            digest,
            amz_date,
            None,
            EMPTY_PAYLOAD_SHA256,
            Vec::new(),
        )
    }

    /// Validate an S3 `PUT` HTTP response.
    pub fn parse_put(&self, response: &Response<Vec<u8>>) -> Result<(), Error> {
        match response.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(()),
            _ => Err(Error::Http),
        }
    }

    /// Validate an S3 `GET` response and verify the body SHA-256 equals `expected_digest`.
    pub fn parse_get(
        &self,
        expected_digest: MediaDigest,
        response: &Response<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>, Error> {
        match response.status() {
            StatusCode::OK => {
                if MediaDigest::from_bytes(response.body()) != expected_digest {
                    return Err(Error::InvalidDigest);
                }
                Ok(Some(response.body().clone()))
            }
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Error::Http),
        }
    }

    /// Validate an S3 `HEAD` HTTP response.
    pub fn parse_head(&self, response: &Response<Vec<u8>>) -> Result<bool, Error> {
        match response.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(Error::Http),
        }
    }

    /// Validate an S3 `DELETE` HTTP response.
    pub fn parse_delete(&self, response: &Response<Vec<u8>>) -> Result<bool, Error> {
        match response.status() {
            StatusCode::NO_CONTENT | StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(Error::Http),
        }
    }

    fn object_canonical_uri(&self, digest: MediaDigest) -> String {
        let hex = digest.to_hex();
        let base_path = self.endpoint.path().trim_end_matches('/');
        let encoded_base = aws_uri_encode_path_preserving_escapes(base_path);
        let object_path = format!("/{}/sha256/{}/{hex}", self.config.bucket, &hex[..2]);
        format!("{encoded_base}{}", aws_uri_encode_path(&object_path))
    }

    fn build_signed_request(
        &self,
        method: Method,
        digest: MediaDigest,
        amz_date: &str,
        content_type: Option<&str>,
        payload_sha256: &str,
        body: Vec<u8>,
    ) -> Result<Request<Vec<u8>>, Error> {
        let date_stamp = validate_amz_date(amz_date)?;
        let canonical_uri = self.object_canonical_uri(digest);
        let origin = format!("{}://{}", self.endpoint.scheme(), self.host_header);
        let full_uri = format!("{origin}{canonical_uri}");

        let (canonical_headers, signed_headers) = match content_type {
            Some(ct) => (
                format!(
                    "content-type:{ct}\nhost:{}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n",
                    self.host_header
                ),
                "content-type;host;x-amz-content-sha256;x-amz-date",
            ),
            None => (
                format!(
                    "host:{}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n",
                    self.host_header
                ),
                "host;x-amz-content-sha256;x-amz-date",
            ),
        };

        let canonical_request = format!(
            "{}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_sha256}",
            method.as_str()
        );
        let credential_scope = format!(
            "{date_stamp}/{}/{SIGV4_SERVICE}/{SIGV4_TERMINATOR}",
            self.config.region
        );
        let canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign =
            format!("{SIGV4_ALGORITHM}\n{amz_date}\n{credential_scope}\n{canonical_hash}");
        let signing_key = derive_signing_key(
            &self.config.secret_access_key,
            date_stamp,
            &self.config.region,
        );
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));
        let authorization = format!(
            "{SIGV4_ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.config.access_key_id
        );

        let mut builder = Request::builder()
            .method(method)
            .uri(full_uri)
            .header(header::HOST, &self.host_header)
            .header("x-amz-content-sha256", payload_sha256)
            .header("x-amz-date", amz_date)
            .header(header::AUTHORIZATION, authorization);
        if let Some(ct) = content_type {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        builder.body(body).map_err(|_| Error::Http)
    }
}

fn validate_non_empty_token(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(Error::InvalidPolicy);
    }
    Ok(())
}

fn validate_amz_date(amz_date: &str) -> Result<&str, Error> {
    let bytes = amz_date.as_bytes();
    if bytes.len() != 16 || bytes[8] != b'T' || bytes[15] != b'Z' {
        return Err(Error::InvalidPolicy);
    }
    if !bytes[..8].iter().all(u8::is_ascii_digit) || !bytes[9..15].iter().all(u8::is_ascii_digit) {
        return Err(Error::InvalidPolicy);
    }
    let month: u8 = amz_date[4..6].parse().map_err(|_| Error::InvalidPolicy)?;
    let day: u8 = amz_date[6..8].parse().map_err(|_| Error::InvalidPolicy)?;
    let hour: u8 = amz_date[9..11].parse().map_err(|_| Error::InvalidPolicy)?;
    let min: u8 = amz_date[11..13].parse().map_err(|_| Error::InvalidPolicy)?;
    let sec: u8 = amz_date[13..15].parse().map_err(|_| Error::InvalidPolicy)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return Err(Error::InvalidPolicy);
    }
    Ok(&amz_date[..8])
}

fn aws_uri_encode_path_preserving_escapes(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push(bytes[i + 1].to_ascii_uppercase() as char);
            out.push(bytes[i + 2].to_ascii_uppercase() as char);
            i += 3;
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
            i += 1;
        } else {
            out.push('%');
            out.push_str(&hex::encode_upper([byte]));
            i += 1;
        }
    }
    out
}

fn aws_uri_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            let upper = hex::encode_upper([byte]);
            out.push_str(&upper);
        }
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

fn derive_signing_key(secret_access_key: &str, date_stamp: &str, region: &str) -> [u8; 32] {
    let mut initial_key = Vec::with_capacity(4 + secret_access_key.len());
    initial_key.extend_from_slice(b"AWS4");
    initial_key.extend_from_slice(secret_access_key.as_bytes());
    let k_date = hmac_sha256(&initial_key, date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, SIGV4_SERVICE.as_bytes());
    hmac_sha256(&k_service, SIGV4_TERMINATOR.as_bytes())
}
