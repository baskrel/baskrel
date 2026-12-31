//! Runtime-neutral entry points for the trusted sign-in website and the staff MCP resource.
#![forbid(unsafe_code)]
mod approval;
mod browser;
#[cfg(any(feature = "inventory", feature = "feeds", feature = "register"))]
pub mod operations;
pub mod policy;
pub mod requests;
pub use requests::{Binding, StaffHost};
mod selection;
mod transport;
pub use approval::{ApprovalPrompt, Reviewer};
pub use browser::{Approved, Browser};
pub use selection::{Current, Selection, SwitchPrompt};

use baskrel_access::{Access, Session};
use baskrel_access_postgres::{self as pg, Error, StoredOperation, StoredPermission};
use baskrel_mcp_http::Endpoint;
use baskrel_oauth::{Error as OAuthError, Grant, Server};
use baskrel_oauth_postgres::{self as grants, Scope};
use baskrel_passkeys_postgres::Site;
use http::{Request, Response};
use sqlx::{PgConnection, Postgres, Transaction};
use std::{marker::PhantomData, sync::Arc};

type Reply = Response<Vec<u8>>;
type Tx<'a> = Transaction<'a, Postgres>;

pub struct Gateway<C> {
    store: u64,
    oauth: Server,
    endpoint: Endpoint,
    site: Site,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    command: PhantomData<fn() -> C>,
}
impl<C: StoredOperation> Gateway<C>
where
    C::Permission: StoredPermission,
{
    /// The issuer also hosts the independent sign-in and confirmation site.
    pub fn new(
        store: u64,
        oauth: Server,
        origins: &[&str],
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let endpoint =
            Endpoint::new(oauth.resource(), oauth.issuer(), origins).map_err(|_| Error::Invalid)?;
        let issuer = url::Url::parse(oauth.issuer()).map_err(|_| Error::Invalid)?;
        let clock = Arc::new(clock);
        let now = clock.clone();
        let site = Site::new(
            issuer.domain().ok_or(Error::Invalid)?,
            oauth.issuer(),
            move || now(),
        )?;
        Ok(Self {
            store,
            oauth,
            endpoint,
            site,
            clock,
            command: PhantomData,
        })
    }
    pub fn oauth(&self) -> &Server {
        &self.oauth
    }
    fn scope(&self) -> Scope<'_> {
        Scope {
            store: self.store,
            issuer: self.oauth.issuer(),
            resource: self.oauth.resource(),
            now_ms: (self.clock)(),
        }
    }
    /// Invalid grants may revoke an entire family. Commit these denials before
    /// responding, and withhold credentials until the transaction succeeds.
    pub async fn token(&self, db: &mut PgConnection, request: Request<Vec<u8>>) -> Reply {
        let grant = match self.oauth.token(&request) {
            Ok(grant) => grant,
            Err(error) => return error.response(),
        };
        let result = pg::run(db, self.store, (), async |tx, a: &mut Access<C, ()>| {
            let scope = self.scope();
            match grant {
                Grant::Code {
                    client,
                    ref code,
                    ref redirect,
                    verifier,
                } => grants::exchange(tx, a, scope, client, code, redirect, verifier).await,
                Grant::RejectCode { client, ref code } => {
                    grants::reject_code(tx, a, scope, client, code).await?;
                    Ok(None)
                }
                Grant::Refresh {
                    client,
                    ref refresh_token,
                } => grants::refresh(tx, a, scope, client, refresh_token).await,
            }
        })
        .await;
        match result {
            Ok(Some(pair)) => {
                baskrel_oauth::tokens(&pair.access_token, &pair.refresh_token, pair.expires_in)
            }
            Ok(None) => OAuthError::InvalidGrant.response(),
            Err(_) => OAuthError::Unavailable.response(),
        }
    }
}
