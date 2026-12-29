//! Provider-neutral payment gateway request/outcome DTOs and async trait.

use std::fmt;

use baskrel_values::Money;

use crate::ProviderReference;

/// Operation kind for status inquiry reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayOperation {
    Authorize,
    Capture,
    Void,
    Refund,
}

/// Request to place an authorization hold against a single-use payment token.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthorizeRequest<C> {
    pub attempt_id: u64,
    pub account: String,
    pub provider_order_id: String,
    pub amount: Money<C>,
    pub token: String,
}

impl<C: fmt::Debug> fmt::Debug for AuthorizeRequest<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizeRequest")
            .field("attempt_id", &self.attempt_id)
            .field("account", &self.account)
            .field("provider_order_id", &self.provider_order_id)
            .field("amount", &self.amount)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Request to capture funds against an open authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRequest<C> {
    pub attempt_id: u64,
    pub account: String,
    pub authorization: ProviderReference,
    pub amount: Money<C>,
}

/// Request to void an open authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoidRequest {
    pub attempt_id: u64,
    pub account: String,
    pub authorization: ProviderReference,
}

/// Request to refund funds against a verified capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefundRequest<C> {
    pub attempt_id: u64,
    pub account: String,
    pub capture: ProviderReference,
    pub amount: Money<C>,
}

/// Request to verify the final outcome of an uncertain gateway operation.
#[derive(Clone, PartialEq, Eq)]
pub struct StatusInquiryRequest<C> {
    pub attempt_id: u64,
    pub account: String,
    pub operation: GatewayOperation,
    pub provider_order_id: String,
    pub parent_txn_number: Option<String>,
    pub amount: Option<Money<C>>,
    pub token: Option<String>,
}

impl<C: fmt::Debug> fmt::Debug for StatusInquiryRequest<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatusInquiryRequest")
            .field("attempt_id", &self.attempt_id)
            .field("account", &self.account)
            .field("operation", &self.operation)
            .field("provider_order_id", &self.provider_order_id)
            .field("parent_txn_number", &self.parent_txn_number)
            .field("amount", &self.amount)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Outcome returned by a payment gateway operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayOutcome {
    Approved {
        provider_ref: ProviderReference,
        occurred_ms: i64,
    },
    Declined {
        code: Option<String>,
        occurred_ms: i64,
    },
    Uncertain,
}

/// Result of querying a gateway for the status of a prior operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusResult {
    Final(GatewayOutcome),
    PendingOrUnknown,
}

/// Errors returned by gateway adapters before a final or uncertain outcome is produced.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GatewayError {
    InvalidRequest,
    Transport(String),
    Protocol(String),
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest => f.write_str("invalid gateway request"),
            Self::Transport(msg) => write!(f, "gateway transport error: {msg}"),
            Self::Protocol(msg) => write!(f, "gateway protocol error: {msg}"),
        }
    }
}

impl std::error::Error for GatewayError {}

/// Async contract implemented by payment gateway adapters.
///
/// Implementations must execute network I/O outside database transactions.
pub trait PaymentGateway<C> {
    fn authorize(
        &self,
        request: AuthorizeRequest<C>,
    ) -> impl Future<Output = Result<GatewayOutcome, GatewayError>> + Send;

    fn capture(
        &self,
        request: CaptureRequest<C>,
    ) -> impl Future<Output = Result<GatewayOutcome, GatewayError>> + Send;

    fn void(
        &self,
        request: VoidRequest,
    ) -> impl Future<Output = Result<GatewayOutcome, GatewayError>> + Send;

    fn refund(
        &self,
        request: RefundRequest<C>,
    ) -> impl Future<Output = Result<GatewayOutcome, GatewayError>> + Send;

    fn inquire_status(
        &self,
        request: StatusInquiryRequest<C>,
    ) -> impl Future<Output = Result<StatusResult, GatewayError>> + Send;
}
