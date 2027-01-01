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

struct HistoryAccess {
    context: BuyerContext,
    grant: Delegation,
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

    async fn authorize(&self, tx: &mut Tx<'_>) -> Result<HistoryAccess, Error> {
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
        Ok(HistoryAccess { context, grant })
    }

    async fn recheck_authority(&self, tx: &mut Tx<'_>, access: HistoryAccess) -> Result<(), Error> {
        // A lock wait during projection may have outlasted either deadline.
        access.context.authorize(tx).await?;
        Authority::new(self.store as i64, self.server)
            .lock_grant(tx, access.grant.id())
            .await
            .map_err(denied)?
            .filter(|current| *current == access.grant)
            .ok_or(Error::Unauthorized)?;
        Ok(())
    }

    /// Check live authority before advertising the private tools.
    pub async fn discover(&self, tx: &mut Tx<'_>) -> Result<(), Error> {
        let access = self.authorize(tx).await?;
        self.recheck_authority(tx, access).await
    }

    pub async fn list(
        &self,
        tx: &mut Tx<'_>,
        query: &BuyerQuery,
        after: Option<&BuyerCursor>,
    ) -> Result<BuyerPage, Error> {
        let access = self.authorize(tx).await?;
        let page = crate::list_buyer_orders(tx, access.context, query, after).await?;
        self.recheck_authority(tx, access).await?;
        Ok(page)
    }

    pub async fn status(
        &self,
        tx: &mut Tx<'_>,
        key: PurchaseRef<'_>,
    ) -> Result<Option<BuyerStatus>, Error> {
        let access = self.authorize(tx).await?;
        let status = crate::buyer_status(tx, access.context, key).await?;
        self.recheck_authority(tx, access).await?;
        Ok(status)
    }

    pub async fn detail<C: Currency>(
        &self,
        tx: &mut Tx<'_>,
        key: PurchaseRef<'_>,
        currency: C,
    ) -> Result<Option<BuyerDetail<C>>, Error> {
        let access = self.authorize(tx).await?;
        let detail = crate::buyer_detail(tx, access.context, key, currency).await?;
        self.recheck_authority(tx, access).await?;
        Ok(detail)
    }
}
