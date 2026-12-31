use crate::types::{
    ApprovalStatus, CustomerAccount, validate_approval_transition, validate_key, validate_limit,
};
use baskrel_access::{Actor, Effect, Kind, Operation, Permission, Protection};
use baskrel_mcp::{Arguments, Error as McpError, Input, Tool};
use std::collections::BTreeSet;

pub mod profile;

/// Permissions for customer account MCP tools.
///
/// `Lookup` and `ListDirectory` stay `Routine`. All four mutators
/// (`SetApproval`, `AssignTier`, `BlockAccount`, `UnblockAccount`) require
/// `Protection::Confirm` and bind confirmation to the locked row's
/// `expected_revision` from [`AccountSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountPermission {
    Lookup,
    ListDirectory,
    SetApproval,
    AssignTier,
    BlockAccount,
    UnblockAccount,
}

impl AccountPermission {
    /// Map existing rules to the adopted policy. Keep legacy Confirm overrides at adoption.
    pub const fn effect(self, code: u32) -> Effect {
        match self {
            Self::Lookup
            | Self::ListDirectory
            | Self::SetApproval
            | Self::AssignTier
            | Self::BlockAccount
            | Self::UnblockAccount => Effect {
                code,
                kind: Kind::Configurable,
            },
        }
    }
}

impl Permission for AccountPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Lookup | Self::ListDirectory => Protection::Routine,
            Self::SetApproval | Self::AssignTier | Self::BlockAccount | Self::UnblockAccount => {
                Protection::Confirm
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccountAction {
    Lookup {
        account_id: u64,
    },
    ListDirectory {
        status: Option<ApprovalStatus>,
        blocked_only: bool,
        limit: u32,
    },
    SetApproval {
        account_id: u64,
        expected_revision: u64,
        status: ApprovalStatus,
        reason_code: Option<String>,
    },
    AssignTier {
        account_id: u64,
        expected_revision: u64,
        tier_key: String,
    },
    Block {
        account_id: u64,
        expected_revision: u64,
        reason_code: Option<String>,
    },
    Unblock {
        account_id: u64,
        expected_revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountCommand {
    pub store: u64,
    pub action: AccountAction,
}

impl Operation for AccountCommand {
    type Permission = AccountPermission;

    fn permission(&self) -> Self::Permission {
        match &self.action {
            AccountAction::Lookup { .. } => AccountPermission::Lookup,
            AccountAction::ListDirectory { .. } => AccountPermission::ListDirectory,
            AccountAction::SetApproval { .. } => AccountPermission::SetApproval,
            AccountAction::AssignTier { .. } => AccountPermission::AssignTier,
            AccountAction::Block { .. } => AccountPermission::BlockAccount,
            AccountAction::Unblock { .. } => AccountPermission::UnblockAccount,
        }
    }

    fn target(&self) -> u64 {
        match &self.action {
            AccountAction::Lookup { account_id }
            | AccountAction::SetApproval { account_id, .. }
            | AccountAction::AssignTier { account_id, .. }
            | AccountAction::Block { account_id, .. }
            | AccountAction::Unblock { account_id, .. } => *account_id,
            AccountAction::ListDirectory { .. } => self.store,
        }
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
    }
}

/// Snapshot of locked database state passed to customer account MCP tool preparation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountSnapshot {
    pub store: u64,
    pub account: Option<CustomerAccount>,
    pub tier_exists: bool,
}

const LOOKUP_INPUTS: &[Input] = &[Input::Positive("account_id")];
const LIST_INPUTS: &[Input] = &[
    Input::Text("status", 32),
    Input::Flag("blocked_only"),
    Input::Positive("limit"),
];
const SET_APPROVAL_INPUTS: &[Input] = &[
    Input::Positive("account_id"),
    Input::Text("expected_revision", 20),
    Input::Text("status", 32),
    Input::Text("reason_code", 64),
];
const ASSIGN_TIER_INPUTS: &[Input] = &[
    Input::Positive("account_id"),
    Input::Text("expected_revision", 20),
    Input::Text("tier_key", 64),
];
const BLOCK_INPUTS: &[Input] = &[
    Input::Positive("account_id"),
    Input::Text("expected_revision", 20),
    Input::Text("reason_code", 64),
];
const UNBLOCK_INPUTS: &[Input] = &[
    Input::Positive("account_id"),
    Input::Text("expected_revision", 20),
];

fn ensure_store(snapshot: &AccountSnapshot) -> Result<u64, McpError> {
    if snapshot.store == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(snapshot.store)
}

fn parse_positive_u64(raw: &str) -> Result<u64, McpError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(McpError::InvalidArguments);
    }
    let parsed = raw.parse::<u64>().map_err(|_| McpError::InvalidArguments)?;
    if parsed == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(parsed)
}

fn parse_optional_key(raw: &str) -> Result<Option<String>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        validate_key(raw)
            .map(|k| Some(k.to_owned()))
            .map_err(|_| McpError::InvalidArguments)
    }
}

fn parse_filter_status(raw: &str) -> Result<Option<ApprovalStatus>, McpError> {
    if raw.is_empty() {
        return Ok(None);
    }
    ApprovalStatus::parse_db(raw)
        .map(Some)
        .map_err(|_| McpError::InvalidArguments)
}

fn parse_target_status(raw: &str) -> Result<ApprovalStatus, McpError> {
    match raw {
        "pending" => Ok(ApprovalStatus::Pending),
        "approved" => Ok(ApprovalStatus::Approved),
        "disapproved" => Ok(ApprovalStatus::Disapproved),
        _ => Err(McpError::InvalidArguments),
    }
}

fn require_matching_account(
    snapshot: &AccountSnapshot,
    account_id: u64,
    expected_revision: u64,
) -> Result<&CustomerAccount, McpError> {
    match &snapshot.account {
        Some(acct)
            if acct.store == snapshot.store
                && acct.account_id == account_id
                && acct.revision == expected_revision
                && acct.erased_at_ms.is_none() =>
        {
            Ok(acct)
        }
        _ => Err(McpError::InvalidArguments),
    }
}

fn prepare_lookup(
    snapshot: &AccountSnapshot,
    args: &Arguments,
) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let account_id = args.positive("account_id")?;
    if let Some(acct) = &snapshot.account
        && (acct.store != store || acct.account_id != account_id)
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(AccountCommand {
        store,
        action: AccountAction::Lookup { account_id },
    })
}

fn prepare_list(snapshot: &AccountSnapshot, args: &Arguments) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let status = parse_filter_status(args.text("status")?)?;
    let blocked_only = args.flag("blocked_only")?;
    let limit = u32::try_from(args.positive("limit")?).map_err(|_| McpError::InvalidArguments)?;
    validate_limit(limit).map_err(|_| McpError::InvalidArguments)?;
    Ok(AccountCommand {
        store,
        action: AccountAction::ListDirectory {
            status,
            blocked_only,
            limit,
        },
    })
}

fn prepare_set_approval(
    snapshot: &AccountSnapshot,
    args: &Arguments,
) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let account_id = args.positive("account_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    let status = parse_target_status(args.text("status")?)?;
    let reason_code = parse_optional_key(args.text("reason_code")?)?;
    let acct = require_matching_account(snapshot, account_id, expected_revision)?;
    validate_approval_transition(acct.approval_status, status)
        .map_err(|_| McpError::InvalidArguments)?;
    Ok(AccountCommand {
        store,
        action: AccountAction::SetApproval {
            account_id,
            expected_revision,
            status,
            reason_code,
        },
    })
}

fn prepare_assign_tier(
    snapshot: &AccountSnapshot,
    args: &Arguments,
) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let account_id = args.positive("account_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    let tier_key = validate_key(args.text("tier_key")?)
        .map(str::to_owned)
        .map_err(|_| McpError::InvalidArguments)?;
    let acct = require_matching_account(snapshot, account_id, expected_revision)?;
    if !snapshot.tier_exists || acct.tier_key == tier_key {
        return Err(McpError::InvalidArguments);
    }
    Ok(AccountCommand {
        store,
        action: AccountAction::AssignTier {
            account_id,
            expected_revision,
            tier_key,
        },
    })
}

fn prepare_block(snapshot: &AccountSnapshot, args: &Arguments) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let account_id = args.positive("account_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    let reason_code = parse_optional_key(args.text("reason_code")?)?;
    let acct = require_matching_account(snapshot, account_id, expected_revision)?;
    if acct.blocked {
        return Err(McpError::InvalidArguments);
    }
    Ok(AccountCommand {
        store,
        action: AccountAction::Block {
            account_id,
            expected_revision,
            reason_code,
        },
    })
}

fn prepare_unblock(
    snapshot: &AccountSnapshot,
    args: &Arguments,
) -> Result<AccountCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let account_id = args.positive("account_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    let acct = require_matching_account(snapshot, account_id, expected_revision)?;
    if !acct.blocked {
        return Err(McpError::InvalidArguments);
    }
    Ok(AccountCommand {
        store,
        action: AccountAction::Unblock {
            account_id,
            expected_revision,
        },
    })
}

/// Build the closed set of customer account MCP tools.
pub fn tools() -> Vec<Tool<AccountCommand, AccountSnapshot>> {
    vec![
        Tool {
            name: "accounts.lookup",
            description: "Look up a customer account by ID in the authorized store.",
            permission: AccountPermission::Lookup,
            inputs: LOOKUP_INPUTS,
            prepare: prepare_lookup,
        },
        Tool {
            name: "accounts.list",
            description: "List customer accounts filtered by approval status and blocked state.",
            permission: AccountPermission::ListDirectory,
            inputs: LIST_INPUTS,
            prepare: prepare_list,
        },
        Tool {
            name: "accounts.set_approval",
            description: "Request confirmation to transition a customer account approval status at its expected revision.",
            permission: AccountPermission::SetApproval,
            inputs: SET_APPROVAL_INPUTS,
            prepare: prepare_set_approval,
        },
        Tool {
            name: "accounts.assign_tier",
            description: "Request confirmation to assign an active customer tier at the account's expected revision.",
            permission: AccountPermission::AssignTier,
            inputs: ASSIGN_TIER_INPUTS,
            prepare: prepare_assign_tier,
        },
        Tool {
            name: "accounts.block",
            description: "Request confirmation to block a customer account at its expected revision.",
            permission: AccountPermission::BlockAccount,
            inputs: BLOCK_INPUTS,
            prepare: prepare_block,
        },
        Tool {
            name: "accounts.unblock",
            description: "Request confirmation to unblock a customer account at its expected revision.",
            permission: AccountPermission::UnblockAccount,
            inputs: UNBLOCK_INPUTS,
            prepare: prepare_unblock,
        },
    ]
}
