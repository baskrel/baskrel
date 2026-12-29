//! SQLx-free point-of-sale domain types, session math, authority contracts,
//! basket quoting, and split-tender settlement planning.
#![forbid(unsafe_code)]

use std::fmt;

pub mod authority;
pub mod basket;
pub mod session;
pub mod tender;

/// Errors returned by pure POS domain operations.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    InvalidState,
    Stale,
    Unauthorized,
    DiscountConflict,
    NotDiscountable,
    UnsupportedLine,
    InvalidTender,
    InsufficientTender,
    OverTender,
    NotReclassifiable,
    InsufficientRefundable,
    Cart(baskrel_cart::Error),
    Coupon(baskrel_coupons::Error),
    Arithmetic(baskrel_values::ArithmeticError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid POS input"),
            Self::InvalidState => f.write_str("invalid POS state transition"),
            Self::Stale => f.write_str("stale POS revision"),
            Self::Unauthorized => f.write_str("unauthorized POS actor"),
            Self::DiscountConflict => {
                f.write_str("coupon and manual discount override cannot be combined")
            }
            Self::NotDiscountable => f.write_str("target line or basket is not discountable"),
            Self::UnsupportedLine => f.write_str("unsupported POS basket line"),
            Self::InvalidTender => f.write_str("invalid POS tender definition or entry"),
            Self::InsufficientTender => f.write_str("insufficient tender to settle balance"),
            Self::OverTender => f.write_str("tender exceeds payable balance"),
            Self::NotReclassifiable => f.write_str("tender kind cannot be reclassified"),
            Self::InsufficientRefundable => f.write_str("insufficient refundable capture balance"),
            Self::Cart(err) => write!(f, "cart quote error: {err:?}"),
            Self::Coupon(err) => write!(f, "coupon evaluation error: {err:?}"),
            Self::Arithmetic(err) => write!(f, "arithmetic error: {err:?}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<baskrel_cart::Error> for Error {
    fn from(err: baskrel_cart::Error) -> Self {
        Self::Cart(err)
    }
}

impl From<baskrel_coupons::Error> for Error {
    fn from(err: baskrel_coupons::Error) -> Self {
        Self::Coupon(err)
    }
}

impl From<baskrel_values::ArithmeticError> for Error {
    fn from(err: baskrel_values::ArithmeticError) -> Self {
        Self::Arithmetic(err)
    }
}
