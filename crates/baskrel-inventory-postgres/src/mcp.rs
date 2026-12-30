//! Staff replenishment reads. The trusted host supplies the store ID as
//! the snapshot and resolves its connection before calling [`crate::low_stock()`].
use baskrel_access::{Actor, Operation, Permission, Protection};
use baskrel_mcp::{Error, Input, Tool};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InventoryPermission {
    /// Read low balances for any location in this store.
    ListLowStock,
}

impl Permission for InventoryPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowStockCommand {
    pub store: u64,
    pub location: i64,
}

impl Operation for LowStockCommand {
    type Permission = InventoryPermission;

    fn permission(&self) -> InventoryPermission {
        InventoryPermission::ListLowStock
    }

    fn target(&self) -> u64 {
        self.location as u64
    }

    fn in_scope(&self, actor: Actor, _: &BTreeSet<InventoryPermission>) -> bool {
        self.store == actor.store && self.location > 0
    }
}

pub fn tools() -> [Tool<LowStockCommand, u64>; 1] {
    [Tool {
        name: "inventory.list_low_stock",
        description: "List variants at or below the reorder threshold for a location. Available quantities and thresholds are in thousandths.",
        permission: InventoryPermission::ListLowStock,
        inputs: &[Input::Positive("location_id")],
        prepare: |&store, args| {
            if store == 0 {
                return Err(Error::InvalidArguments);
            }
            Ok(LowStockCommand {
                store,
                location: args.positive("location_id")? as i64,
            })
        },
    }]
}
