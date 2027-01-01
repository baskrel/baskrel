use super::{BuyerContext, BuyerSession, Error, PurchaseRef, Tx};
use crate::{BuyerCursor, BuyerDetail, BuyerPage, BuyerQuery, BuyerStatus, Currency};
use baskrel_customer_postgres::{Authority, Delegation};
use baskrel_oauth::Server;

/// One bearer credential, never a cached authorization. Start a fresh
/// transaction per request and commit before releasing results.
pub struct DelegatedHistory<'a> {
    store: u64,
    server: &'a Server,
    token: &'a str,
}

fn denied(error: baskrel_customer_postgres::Error) -> Error {
    match error {
        baskrel_customer_postgres::Error::Storage(e) => Error::Database(e),
        _ => Error::Unauthorized,
    }
}

impl<'a> DelegatedHistory<'a> {
    pub fn new(store: u64, server: &'a Server, token: &'a str) -> Self {
        Self {
            store,
            server,
            token,
        }
    }

    async fn authorize(&self, tx: &mut Tx<'_>) -> Result<(BuyerContext, Delegation), Error> {
        if !self.server.is_customer_history() {
            return Err(Error::Unauthorized);
        }
        let authority = Authority::new(self.store as i64, self.server);
        let owner = authority
            .peek_token_subject(tx, self.token)
            .await
            .map_err(denied)?
            .ok_or(Error::Unauthorized)?;
        let session = BuyerSession {
            store: self.store,
            account: owner.account as u64,
            revision: owner.revision as u64,
        };
        if session.customer(tx).await? != owner.customer {
            return Err(Error::Unauthorized);
        }
        let grant = authority
            .lock(tx, self.token)
            .await
            .map_err(denied)?
            .filter(|g| g.subject() == owner)
            .ok_or(Error::Unauthorized)?;
        let context = match (grant.scope(), owner.company, owner.membership) {
            ("orders.read", None, None) => session.into(),
            ("orders.read", Some(c), Some(m)) => session.company(c as u64, m as u64),
            ("company.orders.read", Some(c), Some(m)) => session.company_orders(c as u64, m as u64),
            _ => return Err(Error::Unauthorized),
        };
        Ok((context, grant))
    }

    async fn finish(
        &self,
        tx: &mut Tx<'_>,
        context: BuyerContext,
        grant: Delegation,
    ) -> Result<(), Error> {
        // A lock wait during projection may have outlasted either deadline.
        context.authorize(tx).await?;
        Authority::new(self.store as i64, self.server)
            .lock_grant(tx, grant.id())
            .await
            .map_err(denied)?
            .filter(|current| *current == grant)
            .ok_or(Error::Unauthorized)?;
        Ok(())
    }

    /// Check live authority before advertising the private tools.
    pub async fn discover(&self, tx: &mut Tx<'_>) -> Result<(), Error> {
        let (context, grant) = self.authorize(tx).await?;
        self.finish(tx, context, grant).await
    }

    pub async fn list(
        &self,
        tx: &mut Tx<'_>,
        query: &BuyerQuery,
        after: Option<&BuyerCursor>,
    ) -> Result<BuyerPage, Error> {
        let (context, grant) = self.authorize(tx).await?;
        let page = crate::list_buyer_orders(tx, context, query, after).await?;
        self.finish(tx, context, grant).await?;
        Ok(page)
    }

    pub async fn status(
        &self,
        tx: &mut Tx<'_>,
        key: PurchaseRef<'_>,
    ) -> Result<Option<BuyerStatus>, Error> {
        let (context, grant) = self.authorize(tx).await?;
        let status = crate::buyer_status(tx, context, key).await?;
        self.finish(tx, context, grant).await?;
        Ok(status)
    }

    pub async fn detail<C: Currency>(
        &self,
        tx: &mut Tx<'_>,
        key: PurchaseRef<'_>,
        currency: C,
    ) -> Result<Option<BuyerDetail<C>>, Error> {
        let (context, grant) = self.authorize(tx).await?;
        let detail = crate::buyer_detail(tx, context, key, currency).await?;
        self.finish(tx, context, grant).await?;
        Ok(detail)
    }
}
