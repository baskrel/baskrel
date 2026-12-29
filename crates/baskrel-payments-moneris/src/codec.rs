//! Sans-IO Moneris Gateway XML request builders, receipt validator, and async adapter.

use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use http::{Method, Request, Response, StatusCode, header};

use crate::hosted_tokenization::TemporaryToken;
use crate::xml::{
    escape_xml, format_amount_minor, has_control_char, parse_moneris_timestamp_ms,
    parse_receipt_xml, wrap_envelope,
};
use crate::{Credentials, Error};

const TRANS_TYPE_PREAUTH: &str = "01";
const TRANS_TYPE_COMPLETION: &str = "02";
const TRANS_TYPE_REFUND: &str = "04";
const TRANS_TYPE_VOID: &str = "11";
const CRYPT_TYPE_SSL: &str = "7";
const MAX_ORDER_ID_LEN: usize = 50;
const MAX_TIMEZONE_OFFSET_MINUTES: i32 = 840;
const XML_CONTENT_TYPE: &str = "application/xml; charset=utf-8";

/// Expected receipt invariants verified when decoding a Moneris XML response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedReceipt<'a> {
    pub order_id: &'a str,
    pub trans_type: &'a str,
    pub amount_minor: Option<i64>,
    pub parent_txn_number: Option<&'a str>,
}

fn validate_order_id(order_id: &str) -> Result<(), Error> {
    if order_id.len() > MAX_ORDER_ID_LEN || has_control_char(order_id) {
        return Err(Error::InvalidOrderId);
    }
    ProviderReference::new(order_id, "x").map_err(|_| Error::InvalidOrderId)?;
    Ok(())
}

fn validate_reference(reference: &ProviderReference) -> Result<(), Error> {
    if reference.order_id.len() > MAX_ORDER_ID_LEN
        || has_control_char(&reference.order_id)
        || has_control_char(&reference.txn_number)
    {
        return Err(Error::InvalidReference);
    }
    ProviderReference::new(&reference.order_id, &reference.txn_number)
        .map_err(|_| Error::InvalidReference)?;
    Ok(())
}

fn check_optional_match(actual: Option<&str>, expected: &str) -> Result<(), Error> {
    if let Some(value) = actual
        && value != "null"
        && value != expected
    {
        return Err(Error::InvalidResponse);
    }
    Ok(())
}

fn parse_response_code(raw: &str) -> Option<u16> {
    if raw.len() != 3 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok()
}

/// Sans-IO request builder and strict receipt parser for Canadian Moneris XML.
#[derive(Debug, Clone)]
pub struct MonerisCodec {
    credentials: Credentials,
}

impl MonerisCodec {
    /// Create a codec after validating runtime credentials and timezone offset.
    pub fn new(credentials: Credentials) -> Result<Self, Error> {
        if credentials.store_id.trim().is_empty()
            || credentials.api_token.trim().is_empty()
            || has_control_char(&credentials.store_id)
            || has_control_char(&credentials.api_token)
            || !(-MAX_TIMEZONE_OFFSET_MINUTES..=MAX_TIMEZONE_OFFSET_MINUTES)
                .contains(&credentials.timezone_offset_minutes)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(Self { credentials })
    }

    /// Borrow the runtime credentials used by this codec.
    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    fn build_request(&self, status_check: bool, action: &str) -> Result<Request<Vec<u8>>, Error> {
        let body = wrap_envelope(
            &self.credentials.store_id,
            &self.credentials.api_token,
            status_check,
            action,
        )?;
        Request::builder()
            .method(Method::POST)
            .uri(self.credentials.environment.gateway_url())
            .header(header::CONTENT_TYPE, XML_CONTENT_TYPE)
            .body(body)
            .map_err(|_| Error::InvalidConfig)
    }

    /// Build a `res_preauth_cc` XML request for a single-use Hosted Tokenization token.
    pub fn build_preauth(
        &self,
        token: &TemporaryToken,
        order_id: &str,
        amount_minor: i64,
        status_check: bool,
    ) -> Result<Request<Vec<u8>>, Error> {
        validate_order_id(order_id)?;
        let amount = format_amount_minor(amount_minor)?;
        let data_key = escape_xml(token.as_str())?;
        let order_id = escape_xml(order_id)?;
        let action = format!(
            "<res_preauth_cc><data_key>{data_key}</data_key><order_id>{order_id}</order_id><amount>{amount}</amount><crypt_type>{CRYPT_TYPE_SSL}</crypt_type></res_preauth_cc>"
        );
        self.build_request(status_check, &action)
    }

    /// Build a `completion` XML request against an open authorization reference.
    pub fn build_completion(
        &self,
        auth_ref: &ProviderReference,
        amount_minor: i64,
        status_check: bool,
    ) -> Result<Request<Vec<u8>>, Error> {
        validate_reference(auth_ref)?;
        let amount = format_amount_minor(amount_minor)?;
        let order_id = escape_xml(&auth_ref.order_id)?;
        let txn_number = escape_xml(&auth_ref.txn_number)?;
        let action = format!(
            "<completion><order_id>{order_id}</order_id><comp_amount>{amount}</comp_amount><txn_number>{txn_number}</txn_number><crypt_type>{CRYPT_TYPE_SSL}</crypt_type></completion>"
        );
        self.build_request(status_check, &action)
    }

    /// Build a `purchasecorrection` (void) XML request against an open authorization reference.
    pub fn build_void(
        &self,
        auth_ref: &ProviderReference,
        status_check: bool,
    ) -> Result<Request<Vec<u8>>, Error> {
        validate_reference(auth_ref)?;
        let order_id = escape_xml(&auth_ref.order_id)?;
        let txn_number = escape_xml(&auth_ref.txn_number)?;
        let action = format!(
            "<purchasecorrection><order_id>{order_id}</order_id><txn_number>{txn_number}</txn_number><crypt_type>{CRYPT_TYPE_SSL}</crypt_type></purchasecorrection>"
        );
        self.build_request(status_check, &action)
    }

    /// Build a `refund` XML request against a verified capture reference.
    pub fn build_refund(
        &self,
        capture_ref: &ProviderReference,
        amount_minor: i64,
        status_check: bool,
    ) -> Result<Request<Vec<u8>>, Error> {
        validate_reference(capture_ref)?;
        let amount = format_amount_minor(amount_minor)?;
        let order_id = escape_xml(&capture_ref.order_id)?;
        let txn_number = escape_xml(&capture_ref.txn_number)?;
        let action = format!(
            "<refund><order_id>{order_id}</order_id><amount>{amount}</amount><txn_number>{txn_number}</txn_number><crypt_type>{CRYPT_TYPE_SSL}</crypt_type></refund>"
        );
        self.build_request(status_check, &action)
    }

    /// Strictly validate an HTTP response and classify the Moneris receipt outcome.
    ///
    /// Fails closed on non-200 HTTP status, oversized/hostile XML, mismatched receipt
    /// bindings, or echoed parent transaction IDs. Classifies ambiguous codes,
    /// system errors (`>= 900`), `"null"`, `TimedOut=true`, and `Complete=false`
    /// as [`GatewayOutcome::Uncertain`].
    pub fn parse_response(
        &self,
        expected: &ExpectedReceipt<'_>,
        response: &Response<Vec<u8>>,
    ) -> Result<GatewayOutcome, Error> {
        validate_order_id(expected.order_id)?;
        let expected_amount = expected.amount_minor.map(format_amount_minor).transpose()?;
        if response.status() != StatusCode::OK {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }

        let receipt = parse_receipt_xml(response.body())?;
        check_optional_match(receipt.receipt_id.as_deref(), expected.order_id)?;
        check_optional_match(receipt.trans_type.as_deref(), expected.trans_type)?;
        if let Some(amount) = expected_amount.as_deref() {
            check_optional_match(receipt.trans_amount.as_deref(), amount)?;
        }

        if receipt.timed_out.as_deref() == Some("true")
            || receipt.complete.as_deref() == Some("false")
        {
            return Ok(GatewayOutcome::Uncertain);
        }

        let Some(code_raw) = receipt.response_code.as_deref() else {
            return Ok(GatewayOutcome::Uncertain);
        };
        let Some(code_num) = parse_response_code(code_raw) else {
            return Ok(GatewayOutcome::Uncertain);
        };
        if code_num >= 900 {
            return Ok(GatewayOutcome::Uncertain);
        }

        if receipt.timed_out.as_deref() != Some("false")
            || receipt.complete.as_deref() != Some("true")
        {
            return Ok(GatewayOutcome::Uncertain);
        }

        if receipt.receipt_id.as_deref() != Some(expected.order_id)
            || receipt.trans_type.as_deref() != Some(expected.trans_type)
        {
            return Err(Error::InvalidResponse);
        }
        if let Some(amount) = expected_amount.as_deref()
            && receipt.trans_amount.as_deref() != Some(amount)
        {
            return Err(Error::InvalidResponse);
        }

        match code_num {
            0..=49 => {
                let trans_id = receipt.trans_id.as_deref().ok_or(Error::InvalidResponse)?;
                if has_control_char(trans_id) {
                    return Err(Error::InvalidResponse);
                }
                let provider_ref = ProviderReference::new(expected.order_id, trans_id)
                    .map_err(|_| Error::InvalidResponse)?;
                if expected.parent_txn_number == Some(trans_id) {
                    return Err(Error::InvalidResponse);
                }
                let date = receipt
                    .trans_date
                    .as_deref()
                    .ok_or(Error::InvalidTimestamp)?;
                let time = receipt
                    .trans_time
                    .as_deref()
                    .ok_or(Error::InvalidTimestamp)?;
                let occurred_ms = parse_moneris_timestamp_ms(
                    date,
                    time,
                    self.credentials.timezone_offset_minutes,
                )?;
                Ok(GatewayOutcome::Approved {
                    provider_ref,
                    occurred_ms,
                })
            }
            50 | 51 | 55 | 56 | 57 | 58 | 59 => Ok(GatewayOutcome::Declined {
                code: Some(code_raw.to_string()),
            }),
            _ => Ok(GatewayOutcome::Uncertain),
        }
    }
}

/// Transport-agnostic async HTTP executor injected by the application.
pub trait HttpExchange {
    fn execute(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<Response<Vec<u8>>, GatewayError>> + Send;
}

/// Canadian Moneris adapter implementing [`PaymentGateway`] over an [`HttpExchange`].
#[derive(Debug, Clone)]
pub struct MonerisGateway<T> {
    codec: MonerisCodec,
    exchange: T,
}

impl<T> MonerisGateway<T> {
    /// Pair a validated [`MonerisCodec`] with an application-supplied HTTP transport.
    pub fn new(codec: MonerisCodec, exchange: T) -> Self {
        Self { codec, exchange }
    }

    /// Borrow the underlying codec.
    pub fn codec(&self) -> &MonerisCodec {
        &self.codec
    }

    /// Borrow the underlying HTTP exchange.
    pub fn exchange(&self) -> &T {
        &self.exchange
    }
}

impl<T: HttpExchange> MonerisGateway<T> {
    async fn send_and_parse(
        &self,
        request: Request<Vec<u8>>,
        expected: ExpectedReceipt<'_>,
    ) -> Result<GatewayOutcome, GatewayError> {
        let response = self.exchange.execute(request).await?;
        self.codec
            .parse_response(&expected, &response)
            .map_err(|err| GatewayError::Protocol(err.to_string()))
    }
}

fn build_status_reference(
    order_id: &str,
    parent_txn_number: Option<&str>,
) -> Result<ProviderReference, GatewayError> {
    let parent = parent_txn_number.ok_or(GatewayError::InvalidRequest)?;
    ProviderReference::new(order_id, parent).map_err(|_| GatewayError::InvalidRequest)
}

impl<C, T> PaymentGateway<C> for MonerisGateway<T>
where
    C: Send,
    T: HttpExchange + Sync,
{
    async fn authorize(
        &self,
        request: AuthorizeRequest<C>,
    ) -> Result<GatewayOutcome, GatewayError> {
        let token = TemporaryToken::new(request.token).map_err(|_| GatewayError::InvalidRequest)?;
        let http_req = self
            .codec
            .build_preauth(
                &token,
                &request.provider_order_id,
                request.amount.minor,
                false,
            )
            .map_err(|_| GatewayError::InvalidRequest)?;
        let expected = ExpectedReceipt {
            order_id: &request.provider_order_id,
            trans_type: TRANS_TYPE_PREAUTH,
            amount_minor: Some(request.amount.minor),
            parent_txn_number: None,
        };
        self.send_and_parse(http_req, expected).await
    }

    async fn capture(&self, request: CaptureRequest<C>) -> Result<GatewayOutcome, GatewayError> {
        let http_req = self
            .codec
            .build_completion(&request.authorization, request.amount.minor, false)
            .map_err(|_| GatewayError::InvalidRequest)?;
        let expected = ExpectedReceipt {
            order_id: &request.authorization.order_id,
            trans_type: TRANS_TYPE_COMPLETION,
            amount_minor: Some(request.amount.minor),
            parent_txn_number: Some(&request.authorization.txn_number),
        };
        self.send_and_parse(http_req, expected).await
    }

    async fn void(&self, request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        let http_req = self
            .codec
            .build_void(&request.authorization, false)
            .map_err(|_| GatewayError::InvalidRequest)?;
        let expected = ExpectedReceipt {
            order_id: &request.authorization.order_id,
            trans_type: TRANS_TYPE_VOID,
            amount_minor: None,
            parent_txn_number: Some(&request.authorization.txn_number),
        };
        self.send_and_parse(http_req, expected).await
    }

    async fn refund(&self, request: RefundRequest<C>) -> Result<GatewayOutcome, GatewayError> {
        let http_req = self
            .codec
            .build_refund(&request.capture, request.amount.minor, false)
            .map_err(|_| GatewayError::InvalidRequest)?;
        let expected = ExpectedReceipt {
            order_id: &request.capture.order_id,
            trans_type: TRANS_TYPE_REFUND,
            amount_minor: Some(request.amount.minor),
            parent_txn_number: Some(&request.capture.txn_number),
        };
        self.send_and_parse(http_req, expected).await
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<C>,
    ) -> Result<StatusResult, GatewayError> {
        let outcome = match request.operation {
            GatewayOperation::Authorize => {
                let raw_token = request.token.ok_or(GatewayError::InvalidRequest)?;
                let amount = request.amount.ok_or(GatewayError::InvalidRequest)?;
                let token =
                    TemporaryToken::new(raw_token).map_err(|_| GatewayError::InvalidRequest)?;
                let http_req = self
                    .codec
                    .build_preauth(&token, &request.provider_order_id, amount.minor, true)
                    .map_err(|_| GatewayError::InvalidRequest)?;
                let expected = ExpectedReceipt {
                    order_id: &request.provider_order_id,
                    trans_type: TRANS_TYPE_PREAUTH,
                    amount_minor: Some(amount.minor),
                    parent_txn_number: None,
                };
                self.send_and_parse(http_req, expected).await?
            }
            GatewayOperation::Capture => {
                let amount = request.amount.ok_or(GatewayError::InvalidRequest)?;
                let auth_ref = build_status_reference(
                    &request.provider_order_id,
                    request.parent_txn_number.as_deref(),
                )?;
                let http_req = self
                    .codec
                    .build_completion(&auth_ref, amount.minor, true)
                    .map_err(|_| GatewayError::InvalidRequest)?;
                let expected = ExpectedReceipt {
                    order_id: &auth_ref.order_id,
                    trans_type: TRANS_TYPE_COMPLETION,
                    amount_minor: Some(amount.minor),
                    parent_txn_number: Some(&auth_ref.txn_number),
                };
                self.send_and_parse(http_req, expected).await?
            }
            GatewayOperation::Void => {
                let auth_ref = build_status_reference(
                    &request.provider_order_id,
                    request.parent_txn_number.as_deref(),
                )?;
                let http_req = self
                    .codec
                    .build_void(&auth_ref, true)
                    .map_err(|_| GatewayError::InvalidRequest)?;
                let expected = ExpectedReceipt {
                    order_id: &auth_ref.order_id,
                    trans_type: TRANS_TYPE_VOID,
                    amount_minor: None,
                    parent_txn_number: Some(&auth_ref.txn_number),
                };
                self.send_and_parse(http_req, expected).await?
            }
            GatewayOperation::Refund => {
                let amount = request.amount.ok_or(GatewayError::InvalidRequest)?;
                let capture_ref = build_status_reference(
                    &request.provider_order_id,
                    request.parent_txn_number.as_deref(),
                )?;
                let http_req = self
                    .codec
                    .build_refund(&capture_ref, amount.minor, true)
                    .map_err(|_| GatewayError::InvalidRequest)?;
                let expected = ExpectedReceipt {
                    order_id: &capture_ref.order_id,
                    trans_type: TRANS_TYPE_REFUND,
                    amount_minor: Some(amount.minor),
                    parent_txn_number: Some(&capture_ref.txn_number),
                };
                self.send_and_parse(http_req, expected).await?
            }
        };
        Ok(match outcome {
            GatewayOutcome::Uncertain => StatusResult::PendingOrUnknown,
            final_outcome => StatusResult::Final(final_outcome),
        })
    }
}
