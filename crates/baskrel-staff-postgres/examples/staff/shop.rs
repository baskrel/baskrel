//! Adapt a selected set of pre-policy tools. Only scalar identifiers, page
//! boundaries, revisions and a keyed commitment to the view survive a request.
use super::*;
use baskrel_access_postgres::StoredPermission;
use baskrel_catalog_postgres::{
    self as catalog,
    mcp::{CatalogAction as C, CatalogCommand, CatalogPermission, CatalogSnapshot},
};
use baskrel_inventory_postgres::{self as inventory, Key, mcp::StockCommand};
use baskrel_mcp::{Field, Input, Tool};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::json;
use sha2::Sha256;
use std::collections::BTreeMap;

/// All categories are visible. Product and stock access use the server's
/// current assignments. Inventory belongs to this store's isolated database.
pub struct Scope {
    pub products: BTreeSet<i64>,
    pub channels: BTreeMap<i64, String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Query {
    Products {
        after: Option<i64>,
        limit: i64,
    },
    Variants {
        product: i64,
        after: i64,
        limit: i64,
    },
    Variant {
        variant: i64,
    },
    Categories {
        after: i64,
        limit: i64,
    },
    Product {
        product: i64,
    },
    Archive {
        product: i64,
        revision: u64,
    },
    ArchivePreview {
        product: i64,
        revision: u64,
    },
    GroupedReplace {
        parent: i64,
        revision: Option<u64>,
        input: [u8; 32],
        scope: [u8; 32],
    },
    GroupedPreview {
        parent: i64,
        revision: Option<u64>,
        input: [u8; 32],
        scope: [u8; 32],
    },
    GroupedRead {
        parent: i64,
    },
    GroupedPause {
        parent: i64,
        revision: u64,
        scope: [u8; 32],
    },
    GroupedPausePreview {
        parent: i64,
        revision: u64,
        scope: [u8; 32],
    },
    Stock {
        location: i64,
        variant: i64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Command {
    id: u64,
    store: u64,
    policy: u64,
    effect: u32,
    query: Query,
    projection: [u8; 32],
}

enum Domain {
    Catalog(CatalogCommand),
    Inventory(StockCommand),
}

impl Command {
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    fn domain(&self) -> Option<Domain> {
        let store = self.store;
        let action = match self.query {
            Query::Products { after, limit } => C::ListProducts {
                after_product_id: after,
                limit,
            },
            Query::Variants { product, .. } => C::ListVariants {
                product_id: product,
            },
            Query::Variant { variant } => C::GetVariant {
                variant_id: variant,
            },
            Query::Categories { .. } => C::ListCategories,
            Query::Product { product } | Query::ArchivePreview { product, .. } => C::GetProduct {
                product_id: product,
            },
            Query::Archive { product, revision } => C::ArchiveProduct {
                product_id: product,
                expected_revision: revision,
            },
            Query::Stock { location, variant } => {
                return Some(Domain::Inventory(StockCommand {
                    store,
                    key: Key { location, variant },
                }));
            }
            Query::GroupedReplace { .. }
            | Query::GroupedPreview { .. }
            | Query::GroupedRead { .. }
            | Query::GroupedPause { .. }
            | Query::GroupedPausePreview { .. } => {
                return None;
            }
        };
        Some(Domain::Catalog(CatalogCommand { store, action }))
    }

    pub(super) fn alternate(&self) -> Result<Self, Error> {
        let (query, permission) = match self.query {
            Query::Archive { product, revision } => (
                Query::ArchivePreview { product, revision },
                CatalogPermission::Read,
            ),
            Query::ArchivePreview { product, revision } => (
                Query::Archive { product, revision },
                CatalogPermission::ArchiveProduct,
            ),
            Query::GroupedReplace {
                parent,
                revision,
                input,
                scope,
            } => (
                Query::GroupedPreview {
                    parent,
                    revision,
                    input,
                    scope,
                },
                CatalogPermission::Read,
            ),
            Query::GroupedPreview {
                parent,
                revision,
                input,
                scope,
            } => (
                Query::GroupedReplace {
                    parent,
                    revision,
                    input,
                    scope,
                },
                CatalogPermission::ReplaceGrouped,
            ),
            Query::GroupedPause {
                parent,
                revision,
                scope,
            } => (
                Query::GroupedPausePreview {
                    parent,
                    revision,
                    scope,
                },
                CatalogPermission::Read,
            ),
            Query::GroupedPausePreview {
                parent,
                revision,
                scope,
            } => (
                Query::GroupedPause {
                    parent,
                    revision,
                    scope,
                },
                CatalogPermission::DeactivateBundle,
            ),
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            query,
            id: self.id ^ (1 << 63),
            effect: Grant::Catalog(permission).effect(),
            ..self.clone()
        })
    }

    pub(super) fn summary(&self) -> String {
        match self.query {
            Query::Products { after, limit } => {
                format!("Up to {limit} products after {}", after.unwrap_or(0))
            }
            Query::Categories { after, limit } => format!("Up to {limit} categories after {after}"),
            Query::Variants {
                product,
                after,
                limit,
            } => format!("Up to {limit} variants of product {product} after {after}"),
            Query::Variant { variant } => format!("Variant {variant}"),
            Query::Product { product }
            | Query::ArchivePreview { product, .. }
            | Query::Archive { product, .. } => format!("Product {product}"),
            Query::Stock { location, variant } => {
                format!("Variant {variant} at location {location}")
            }
            Query::GroupedReplace { parent, .. }
            | Query::GroupedPreview { parent, .. }
            | Query::GroupedRead { parent }
            | Query::GroupedPause { parent, .. }
            | Query::GroupedPausePreview { parent, .. } => {
                format!("Grouped definition for variant {parent}")
            }
        }
    }
}

// Keep the primary action in the versioned command. Its prerequisites are fixed.
pub(super) fn effects(action: &u32) -> &[u32] {
    static ARCHIVE: std::sync::LazyLock<[u32; 2]> = std::sync::LazyLock::new(|| {
        [
            Grant::Catalog(CatalogPermission::ArchiveProduct).effect(),
            Grant::Catalog(CatalogPermission::Read).effect(),
        ]
    });
    static GROUPED: std::sync::LazyLock<[u32; 2]> = std::sync::LazyLock::new(|| {
        [
            Grant::Catalog(CatalogPermission::ReplaceGrouped).effect(),
            Grant::Catalog(CatalogPermission::Read).effect(),
        ]
    });
    static PAUSE: std::sync::LazyLock<[u32; 2]> = std::sync::LazyLock::new(|| {
        [
            Grant::Catalog(CatalogPermission::DeactivateBundle).effect(),
            Grant::Catalog(CatalogPermission::Read).effect(),
        ]
    });
    if *action == ARCHIVE[0] {
        &*ARCHIVE
    } else if *action == GROUPED[0] {
        &*GROUPED
    } else if *action == PAUSE[0] {
        &*PAUSE
    } else {
        std::slice::from_ref(action)
    }
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self.query {
            Query::GroupedReplace { .. } => {
                return Grant::Catalog(CatalogPermission::ReplaceGrouped);
            }
            Query::GroupedPreview { .. } => return Grant::Catalog(CatalogPermission::Read),
            Query::GroupedRead { .. } | Query::GroupedPausePreview { .. } => {
                return Grant::Catalog(CatalogPermission::Read);
            }
            Query::GroupedPause { .. } => {
                return Grant::Catalog(CatalogPermission::DeactivateBundle);
            }
            _ => {}
        }
        match self.domain() {
            Some(Domain::Catalog(c)) => Grant::Catalog(c.permission()),
            Some(Domain::Inventory(c)) => Grant::Inventory(c.permission()),
            None => Grant::Catalog(CatalogPermission::Read),
        }
    }
    fn target(&self) -> u64 {
        if let Query::GroupedReplace { parent, .. }
        | Query::GroupedPreview { parent, .. }
        | Query::GroupedRead { parent }
        | Query::GroupedPause { parent, .. }
        | Query::GroupedPausePreview { parent, .. } = self.query
        {
            return u64::try_from(parent).unwrap_or(0);
        }
        match self.domain() {
            Some(Domain::Catalog(c)) => c.target(),
            Some(Domain::Inventory(c)) => c.target(),
            None => 0,
        }
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((self.policy, effects(&self.effect)))
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        if matches!(
            self.query,
            Query::GroupedReplace { .. } | Query::GroupedPreview { .. }
        ) {
            return actor.store == self.store
                && grants.contains(&Grant::Catalog(CatalogPermission::Read))
                && grants.contains(&Grant::Catalog(CatalogPermission::ReplaceGrouped));
        }
        if matches!(
            self.query,
            Query::GroupedPause { .. } | Query::GroupedPausePreview { .. }
        ) {
            return actor.store == self.store
                && grants.contains(&Grant::Catalog(CatalogPermission::Read))
                && grants.contains(&Grant::Catalog(CatalogPermission::DeactivateBundle));
        }
        if matches!(self.query, Query::GroupedRead { .. }) {
            return actor.store == self.store
                && grants.contains(&Grant::Catalog(CatalogPermission::Read));
        }
        match self.domain() {
            Some(Domain::Catalog(c)) => {
                let current = grants
                    .iter()
                    .filter_map(|g| match g {
                        Grant::Catalog(p) => Some(*p),
                        _ => None,
                    })
                    .collect::<BTreeSet<_>>();
                (!matches!(
                    self.query,
                    Query::Archive { .. } | Query::ArchivePreview { .. }
                ) || current.contains(&CatalogPermission::Read)
                    && current.contains(&CatalogPermission::ArchiveProduct))
                    && c.in_scope(actor, &current)
            }
            Some(Domain::Inventory(c)) => c.in_scope(
                actor,
                &grants
                    .iter()
                    .filter_map(|g| match g {
                        Grant::Inventory(p) => Some(*p),
                        _ => None,
                    })
                    .collect(),
            ),
            None => false,
        }
    }
}

pub struct Snapshot {
    pub(super) command: Command,
    arguments: Vec<u8>,
    data: Data,
    now_ms: i64,
}

fn catalog_tools() -> impl Iterator<Item = Tool<CatalogCommand, CatalogSnapshot>> {
    catalog::mcp::tools().into_iter().filter(|t| {
        matches!(
            t.name,
            "catalog.list_products"
                | "catalog.list_variants"
                | "catalog.get_variant"
                | "catalog.list_categories"
                | "catalog.get_product"
                | "catalog.archive_product"
                | "catalog.replace_grouped"
                | "catalog.get_grouped"
                | "catalog.pause_grouped"
        )
    })
}

pub(super) fn registry() -> Result<Registry<Command, Snapshot>, ToolError> {
    let mut tools = Registry::new(
        catalog_tools()
            .map(|t| Tool {
                name: t.name,
                description: match t.name {
                    "catalog.list_products" => "List 1–50 assigned products by ID. Use empty after_product_id or the last product ID.",
                    "catalog.list_variants" => "List 1–50 variants of a product by ID. Use empty after_variant_id or the last variant ID.",
                    "catalog.list_categories" => "List 1–50 categories by ID. Use empty after_category_id or the last category ID.",
                    _ => t.description,
                },
                permission: Grant::Catalog(t.permission),
                inputs: match t.name {
                    "catalog.list_variants" => &[
                        Input::Positive("product_id"),
                        Input::Text("after_variant_id", 19),
                        Input::Positive("limit"),
                    ],
                    "catalog.list_categories" => &[
                        Input::Text("after_category_id", 19),
                        Input::Positive("limit"),
                    ],
                    "catalog.archive_product" => &[
                        Input::Positive("product_id"),
                        Input::Text("expected_revision", 20),
                        Input::Flag("preview"),
                        Input::Text("request_key", 128),
                    ],
                    "catalog.replace_grouped" => &[
                        Input::Text("definition_json", 32_768),
                        Input::Text("expected_revision", 20),
                        Input::Flag("preview"),
                        Input::Text("request_key", 128),
                    ],
                    "catalog.pause_grouped" => &[
                        Input::Positive("parent_variant_id"),
                        Input::Text("expected_revision", 20),
                        Input::Flag("preview"),
                        Input::Text("request_key", 128),
                    ],
                    _ => t.inputs,
                },
                prepare: Snapshot::prepare,
            })
            .chain(inventory::mcp::stock_tools().map(|t| Tool {
                name: t.name,
                description: t.description,
                permission: Grant::Inventory(t.permission),
                inputs: t.inputs,
                prepare: Snapshot::prepare,
            })),
    )?;
    tools.require(
        "catalog.archive_product",
        [Grant::Catalog(CatalogPermission::Read)],
    )?;
    tools.require(
        "catalog.replace_grouped",
        [Grant::Catalog(CatalogPermission::Read)],
    )?;
    tools.require(
        "catalog.pause_grouped",
        [Grant::Catalog(CatalogPermission::Read)],
    )?;
    Ok(tools)
}

fn cursor(args: &Arguments, name: &str) -> Result<i64, Error> {
    let value = args.text(name).map_err(|_| Error::Invalid)?;
    if value.is_empty() {
        return Ok(0);
    }
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0 && value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(Error::Invalid)
}

impl Snapshot {
    fn prepare(&self, args: &Arguments) -> Result<Command, ToolError> {
        if args.canonical("")? != self.arguments {
            return Err(ToolError::InvalidArguments);
        }
        Ok(self.command.clone())
    }

    pub(super) async fn load(
        tx: &mut Tx<'_>,
        binding: Binding,
        scope: Scope,
        key: &[u8; 32],
        id: u64,
        name: &str,
        args: &Arguments,
    ) -> Result<Self, Error> {
        if name == "catalog.replace_grouped" {
            let input = args.canonical(name).map_err(|_| Error::Invalid)?;
            let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
            mac.update(b"staff-grouped-input-v1");
            mac.update(&id.to_be_bytes());
            mac.update(&input);
            let digest = mac.finalize().into_bytes().into();
            let view = Self::grouped(tx, binding, scope, key, id, args, digest).await?;
            sqlx::query(
                "INSERT INTO staff_private_inputs(store,command,session,expires_ms,input)
                 VALUES($1,$2,$3,$4,$5)",
            )
            .bind(i64::try_from(view.command.store)?)
            .bind(i64::try_from(id)?)
            .bind(i64::try_from(binding.session.key().1)?)
            .bind(
                binding
                    .session
                    .expires_ms()
                    .min(binding.now_ms.saturating_add(120_000)),
            )
            .bind(input)
            .execute(&mut **tx)
            .await?;
            return Ok(view);
        }
        let store = binding.session.actor().store;
        let (query, permission) = if let Some(tool) = catalog_tools().find(|t| t.name == name) {
            let mut source = CatalogSnapshot {
                store,
                ..Default::default()
            };
            if tool.permission == CatalogPermission::ArchiveProduct {
                let product =
                    i64::try_from(args.positive("product_id").map_err(|_| Error::Invalid)?)?;
                source.product = Some(scope.product(tx, store, product).await?);
            }
            if name == "catalog.pause_grouped" {
                let parent = i64::try_from(
                    args.positive("parent_variant_id")
                        .map_err(|_| Error::Invalid)?,
                )?;
                source.grouped = scope
                    .grouped(tx, store, parent)
                    .await?
                    .into_iter()
                    .find(|item| item.definition.parent_variant_id == parent);
            }
            let command = (tool.prepare)(&source, args).map_err(|_| Error::Invalid)?;
            if command.permission() != tool.permission || command.store != store {
                return Err(Error::Invalid);
            }
            let limit = || {
                args.positive("limit")
                    .map(|n| n as i64)
                    .map_err(|_| Error::Invalid)
            };
            let query = match command.action {
                C::ListProducts {
                    after_product_id,
                    limit,
                } => Query::Products {
                    after: after_product_id,
                    limit,
                },
                C::ListVariants { product_id } => Query::Variants {
                    product: product_id,
                    after: cursor(args, "after_variant_id")?,
                    limit: limit()?,
                },
                C::GetVariant { variant_id } => Query::Variant {
                    variant: variant_id,
                },
                C::ListCategories => Query::Categories {
                    after: cursor(args, "after_category_id")?,
                    limit: limit()?,
                },
                C::GetProduct { product_id } => Query::Product {
                    product: product_id,
                },
                C::GetGrouped { parent_variant_id } => Query::GroupedRead {
                    parent: parent_variant_id,
                },
                C::PauseGrouped {
                    parent_variant_id,
                    expected_revision,
                } => Query::GroupedPause {
                    parent: parent_variant_id,
                    revision: expected_revision,
                    scope: scope.binding(key)?,
                },
                C::ArchiveProduct {
                    product_id,
                    expected_revision,
                } => Query::Archive {
                    product: product_id,
                    revision: expected_revision,
                },
                _ => return Err(Error::Invalid),
            };
            (query, Grant::Catalog(tool.permission))
        } else {
            let [tool] = inventory::mcp::stock_tools();
            if name != tool.name {
                return Err(Error::Invalid);
            }
            let command = (tool.prepare)(&store, args).map_err(|_| Error::Invalid)?;
            if command.permission() != tool.permission || command.store != store {
                return Err(Error::Invalid);
            }
            (
                Query::Stock {
                    location: command.key.location,
                    variant: command.key.variant,
                },
                Grant::Inventory(tool.permission),
            )
        };
        let command = Command {
            id,
            store,
            policy: binding.policy_revision,
            effect: permission.effect(),
            query,
            projection: [0; 32],
        };
        let mut view = Self::reload(tx, binding, scope, key, &command).await?;
        view.arguments = args.canonical("").map_err(|_| Error::Invalid)?;
        Ok(view)
    }
}

enum Data {
    Rows(String),
    Stock(i64, i64),
    Archive(Box<catalog::StoredProduct>),
    Grouped {
        original: Option<Box<catalog::StoredGrouped>>,
        proposed: Box<CatalogCommand>,
    },
    GroupedRead(Vec<catalog::StoredGrouped>),
    GroupedPause(Vec<catalog::StoredGrouped>),
}

fn rows(value: serde_json::Value) -> Result<Data, Error> {
    let text = value.to_string();
    if text.len() > 64 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(Data::Rows(text))
}

fn variant(product: i64, id: i64, sku: &str, revision: i64) -> serde_json::Value {
    json!({
        "variant_id": id.to_string(), "product_id": product.to_string(),
        "sku": sku, "revision": revision.to_string()
    })
}

impl Scope {
    fn binding(&self, key: &[u8; 32]) -> Result<[u8; 32], Error> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
        mac.update(b"staff-grouped-scope-v1");
        mac.update(
            &serde_json::to_vec(&(&self.products, &self.channels)).map_err(|_| Error::Invalid)?,
        );
        Ok(mac.finalize().into_bytes().into())
    }

    fn include_target(
        &self,
        target: &impl Serialize,
        variants: &mut BTreeSet<i64>,
    ) -> Result<(), Error> {
        let target = serde_json::to_value(target).map_err(|_| Error::Invalid)?;
        if let Some(physical) = target.get("Physical") {
            let location = physical
                .get("location_id")
                .and_then(|v| v.as_i64())
                .ok_or(Error::Invalid)?;
            let stock_variant = physical
                .get("stock_variant_id")
                .and_then(|v| v.as_i64())
                .ok_or(Error::Invalid)?;
            if !self.channels.contains_key(&location) {
                return Err(Error::Missing);
            }
            variants.insert(stock_variant);
        }
        Ok(())
    }

    // Read current definitions for authorization, including paused children.
    // This is not a promise that the graph can be sold.
    async fn grouped(
        &self,
        tx: &mut Tx<'_>,
        store: u64,
        parent: i64,
    ) -> Result<Vec<catalog::StoredGrouped>, Error> {
        catalog::lock_grouped_store(tx, store)
            .await
            .map_err(|_| Error::Missing)?;
        let mut pending = BTreeSet::from([parent]);
        let mut graph = BTreeMap::new();
        let mut variants = BTreeSet::new();
        let mut entries = 0usize;
        while let Some(id) = pending.pop_first() {
            if graph.contains_key(&id) {
                continue;
            }
            if graph.len() >= 256 {
                return Err(Error::Invalid);
            }
            let item = catalog::load_grouped(tx, store, id)
                .await
                .map_err(|_| Error::Missing)?
                .ok_or(Error::Missing)?;
            variants.insert(id);
            for group in &item.definition.groups {
                entries = entries
                    .checked_add(1 + group.choices.len())
                    .ok_or(Error::Invalid)?;
                if entries > 4096 {
                    return Err(Error::Invalid);
                }
                for choice in &group.choices {
                    variants.insert(choice.variant_id);
                    self.include_target(&choice.target, &mut variants)?;
                    if serde_json::to_value(&choice.target).map_err(|_| Error::Invalid)?
                        == "Grouped"
                    {
                        pending.insert(choice.variant_id);
                    }
                }
            }
            graph.insert(id, item);
        }
        let ids: Vec<_> = variants.into_iter().collect();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT variant_id,product_id FROM baskrel_catalog.variants
             WHERE store=$1 AND variant_id=ANY($2) ORDER BY variant_id",
        )
        .bind(i64::try_from(store)?)
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
        if rows.len() != ids.len() {
            return Err(Error::Missing);
        }
        let products: BTreeSet<_> = rows.into_iter().map(|(_, product)| product).collect();
        for product in products {
            self.lock_product(tx, store, product).await?;
        }
        Ok(graph.into_values().collect())
    }

    async fn lock_product(&self, tx: &mut Tx<'_>, store: u64, id: i64) -> Result<(), Error> {
        if !self.products.contains(&id) {
            return Err(Error::Missing);
        }
        sqlx::query(
            "SELECT product_id FROM baskrel_catalog.products
             WHERE store=$1 AND product_id=$2 FOR UPDATE",
        )
        .bind(i64::try_from(store)?)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Missing)?;
        Ok(())
    }

    async fn product(
        &self,
        tx: &mut Tx<'_>,
        store: u64,
        id: i64,
    ) -> Result<catalog::StoredProduct, Error> {
        self.lock_product(tx, store, id).await?;
        catalog::load_product(tx, store, id)
            .await
            .map_err(|_| Error::Invalid)?
            .ok_or(Error::Missing)
    }

    async fn variant(
        &self,
        tx: &mut Tx<'_>,
        store: u64,
        id: i64,
    ) -> Result<catalog::StoredVariant, Error> {
        let parent: i64 = sqlx::query_scalar(
            "SELECT product_id FROM baskrel_catalog.variants WHERE store=$1 AND variant_id=$2",
        )
        .bind(i64::try_from(store)?)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Missing)?;
        self.lock_product(tx, store, parent).await?;
        catalog::load_variant(tx, store, id)
            .await
            .map_err(|_| Error::Invalid)?
            .filter(|v| v.product_id == parent)
            .ok_or(Error::Missing)
    }
}

impl Snapshot {
    async fn grouped(
        tx: &mut Tx<'_>,
        binding: Binding,
        scope: Scope,
        key: &[u8; 32],
        id: u64,
        args: &Arguments,
        digest: [u8; 32],
    ) -> Result<Self, Error> {
        let store = binding.session.actor().store;
        let scope_binding = scope.binding(key)?;
        let raw: serde_json::Value =
            serde_json::from_str(args.text("definition_json").map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?;
        let parent = raw
            .get("parent_variant_id")
            .and_then(|v| v.as_i64())
            .filter(|n| *n > 0)
            .ok_or(Error::Invalid)?;
        catalog::lock_grouped_store(tx, store)
            .await
            .map_err(|_| Error::Invalid)?;
        let original = catalog::load_grouped(tx, store, parent)
            .await
            .map_err(|_| Error::Invalid)?;
        if original.as_ref().is_some_and(|item| !item.active) {
            return Err(Error::Conflict);
        }
        let mut definitions = BTreeMap::new();
        if original.is_some() {
            for item in catalog::load_active_grouped_graph(tx, store, parent)
                .await
                .map_err(|_| Error::Missing)?
            {
                definitions.insert(item.definition.parent_variant_id, item);
            }
        }
        let groups = raw
            .get("groups")
            .and_then(|v| v.as_array())
            .ok_or(Error::Invalid)?;
        if groups.len() > 4096 {
            return Err(Error::Invalid);
        }
        let mut entries = 0usize;
        let mut requested = BTreeSet::new();
        for group in groups {
            let choices = group
                .get("choices")
                .and_then(|v| v.as_array())
                .ok_or(Error::Invalid)?;
            entries = entries
                .checked_add(1 + choices.len())
                .ok_or(Error::Invalid)?;
            if entries > 4096 {
                return Err(Error::Invalid);
            }
            for choice in choices {
                if choice.get("target") == Some(&serde_json::Value::String("Grouped".into())) {
                    let child = choice
                        .get("variant_id")
                        .and_then(|v| v.as_i64())
                        .filter(|id| *id > 0)
                        .ok_or(Error::Invalid)?;
                    if child == parent {
                        return Err(Error::Invalid);
                    }
                    requested.insert(child);
                }
            }
        }
        for child in requested {
            for item in catalog::load_active_grouped_graph(tx, store, child)
                .await
                .map_err(|_| Error::Missing)?
            {
                definitions.insert(item.definition.parent_variant_id, item);
                if definitions.len() > 256 {
                    return Err(Error::Invalid);
                }
            }
        }
        let graph: Vec<_> = definitions.into_values().collect();
        let source = CatalogSnapshot {
            store,
            grouped: original.clone(),
            grouped_dependencies: graph
                .iter()
                .filter(|item| item.definition.parent_variant_id != parent)
                .cloned()
                .collect(),
            ..Default::default()
        };
        let tool = catalog_tools()
            .find(|t| t.name == "catalog.replace_grouped")
            .ok_or(Error::Missing)?;
        let proposed = (tool.prepare)(&source, args).map_err(|_| Error::Invalid)?;
        let C::ReplaceGrouped {
            definition,
            expected_revision: revision,
        } = &proposed.action
        else {
            return Err(Error::Invalid);
        };
        let mut variants = BTreeSet::from([parent]);
        for item in &graph {
            variants.insert(item.definition.parent_variant_id);
            variants.extend(
                item.definition
                    .groups
                    .iter()
                    .flat_map(|g| &g.choices)
                    .map(|c| c.variant_id),
            );
            for choice in item.definition.groups.iter().flat_map(|g| &g.choices) {
                scope.include_target(&choice.target, &mut variants)?;
            }
        }
        variants.extend(
            definition
                .groups
                .iter()
                .flat_map(|g| &g.choices)
                .map(|c| c.variant_id),
        );
        for choice in definition.groups.iter().flat_map(|g| &g.choices) {
            scope.include_target(&choice.target, &mut variants)?;
        }
        let variant_ids: Vec<_> = variants.into_iter().collect();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT variant_id,product_id FROM baskrel_catalog.variants
             WHERE store=$1 AND variant_id=ANY($2) ORDER BY variant_id",
        )
        .bind(i64::try_from(store)?)
        .bind(&variant_ids)
        .fetch_all(&mut **tx)
        .await?;
        if rows.len() != variant_ids.len() {
            return Err(Error::Missing);
        }
        let products: BTreeSet<_> = rows.into_iter().map(|(_, product)| product).collect();
        for product in products {
            scope.lock_product(tx, store, product).await?;
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
        mac.update(b"staff-grouped-terms-v1");
        mac.update(
            &serde_json::to_vec(&(
                graph
                    .iter()
                    .map(|g| (&g.definition, g.revision, g.active))
                    .collect::<Vec<_>>(),
                definition,
                revision,
            ))
            .map_err(|_| Error::Invalid)?,
        );
        let projection = mac.finalize().into_bytes().into();
        let preview = id & (1 << 63) != 0;
        let query = if preview {
            Query::GroupedPreview {
                parent,
                revision: *revision,
                input: digest,
                scope: scope_binding,
            }
        } else {
            Query::GroupedReplace {
                parent,
                revision: *revision,
                input: digest,
                scope: scope_binding,
            }
        };
        Ok(Self {
            command: Command {
                id,
                store,
                policy: binding.policy_revision,
                effect: Grant::Catalog(if preview {
                    CatalogPermission::Read
                } else {
                    CatalogPermission::ReplaceGrouped
                })
                .effect(),
                query,
                projection,
            },
            arguments: args.canonical("").map_err(|_| Error::Invalid)?,
            data: Data::Grouped {
                original: original.map(Box::new),
                proposed: Box::new(proposed),
            },
            now_ms: binding.now_ms,
        })
    }

    pub(super) async fn reload(
        tx: &mut Tx<'_>,
        binding: Binding,
        scope: Scope,
        key: &[u8; 32],
        original: &Command,
    ) -> Result<Self, Error> {
        let store = binding.session.actor().store;
        if store != original.store {
            return Err(Error::Missing);
        }
        if let Query::GroupedReplace {
            input: expected, ..
        }
        | Query::GroupedPreview {
            input: expected, ..
        } = original.query
        {
            let actor = binding.session.actor();
            let profile = match actor.profile {
                baskrel_access::Profile::Admin => -1,
                baskrel_access::Profile::Staff(n) => i64::try_from(n)?,
            };
            let codes: Vec<i64> = sqlx::query_scalar(
                "SELECT grants FROM baskrel_access.profiles WHERE store=$1 AND profile=$2",
            )
            .bind(i64::try_from(store)?)
            .bind(profile)
            .fetch_one(&mut **tx)
            .await?;
            let grants: BTreeSet<_> = codes
                .into_iter()
                .map(|code| Grant::from_code(code.try_into()?).ok_or(Error::Invalid))
                .collect::<Result<_, _>>()?;
            if binding.policy_revision != original.policy || !original.in_scope(actor, &grants) {
                return Err(Error::Missing);
            }
            let base_id = original.id & !(1 << 63);
            let input: Vec<u8> = sqlx::query_scalar(
                "SELECT input FROM staff_private_inputs
                 WHERE store=$1 AND command=$2 AND session=$3 AND expires_ms>$4",
            )
            .bind(i64::try_from(store)?)
            .bind(i64::try_from(base_id)?)
            .bind(i64::try_from(binding.session.key().1)?)
            .bind(binding.now_ms)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Missing)?;
            let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
            mac.update(b"staff-grouped-input-v1");
            mac.update(&base_id.to_be_bytes());
            mac.update(&input);
            let actual: [u8; 32] = mac.finalize().into_bytes().into();
            if actual != expected {
                return Err(Error::Conflict);
            }
            let (name, values): (String, serde_json::Value) =
                serde_json::from_slice(&input).map_err(|_| Error::Invalid)?;
            if name != "catalog.replace_grouped" {
                return Err(Error::Invalid);
            }
            let tools = registry().map_err(|_| Error::Invalid)?;
            let selection = tools
                .select(&grants, &name, &values.to_string())
                .map_err(|_| Error::Missing)?;
            return Self::grouped(
                tx,
                binding,
                scope,
                key,
                original.id,
                selection.arguments(),
                actual,
            )
            .await;
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
        let data = match original.query {
            Query::Products { limit, .. }
            | Query::Categories { limit, .. }
            | Query::Variants { limit, .. }
                if !(1..=50).contains(&limit) =>
            {
                return Err(Error::Invalid);
            }
            Query::Products { after, limit } => {
                let products: Vec<(i64, String, i64)> = sqlx::query_as(
                    "SELECT product_id,title,revision FROM baskrel_catalog.products
                     WHERE store=$1 AND product_id=ANY($2) AND product_id>$3
                     ORDER BY product_id LIMIT $4 FOR SHARE",
                )
                .bind(i64::try_from(store)?)
                .bind(scope.products.iter().copied().collect::<Vec<_>>())
                .bind(after.unwrap_or(0))
                .bind(limit)
                .fetch_all(&mut **tx)
                .await?;
                let page = products
                    .into_iter()
                    .map(|(id, title, revision)| {
                        json!({
                            "product_id": id.to_string(),
                            "title": title,
                            "revision": revision.to_string()
                        })
                    })
                    .collect();
                rows(serde_json::Value::Array(page))?
            }
            Query::Categories { after, limit } => {
                let categories: Vec<(i64, String, Option<i64>, i64)> = sqlx::query_as(
                    "SELECT term_id,label,parent_id,revision FROM baskrel_catalog.taxonomy_terms
                     WHERE store=$1 AND taxonomy=$2 AND term_id>$3
                     ORDER BY term_id LIMIT $4 FOR SHARE",
                )
                .bind(i64::try_from(store)?)
                .bind(catalog::CATEGORY_TAXONOMY)
                .bind(after)
                .bind(limit)
                .fetch_all(&mut **tx)
                .await?;
                let page = categories
                    .into_iter()
                    .map(|(id, label, parent, revision)| {
                        json!({
                            "category_id": id.to_string(),
                            "label": label,
                            "parent_id": parent.map(|id| id.to_string()),
                            "revision": revision.to_string()
                        })
                    })
                    .collect();
                rows(serde_json::Value::Array(page))?
            }
            Query::Product { product } => {
                let p = scope.product(tx, store, product).await?;
                rows(
                    json!({"product_id":product.to_string(),"title":p.title,"slug":p.slug,"revision":p.revision.to_string()}),
                )?
            }
            Query::Variants {
                product,
                after,
                limit,
            } => {
                scope.lock_product(tx, store, product).await?;
                let list: Vec<(i64, String, i64)> = sqlx::query_as(
                    "SELECT variant_id,sku,revision FROM baskrel_catalog.variants
                     WHERE store=$1 AND product_id=$2 AND variant_id>$3
                     ORDER BY variant_id LIMIT $4 FOR SHARE",
                )
                .bind(i64::try_from(store)?)
                .bind(product)
                .bind(after)
                .bind(limit)
                .fetch_all(&mut **tx)
                .await?;
                let page = list
                    .into_iter()
                    .map(|(id, sku, revision)| variant(product, id, &sku, revision))
                    .collect();
                rows(serde_json::Value::Array(page))?
            }
            Query::Variant { variant: id } => {
                let item = scope.variant(tx, store, id).await?;
                rows(variant(
                    item.product_id,
                    id,
                    &item.sku,
                    i64::try_from(item.revision)?,
                ))?
            }
            Query::Stock { location, variant } => {
                let channel = scope
                    .channels
                    .get(&location)
                    .filter(|c| !c.trim().is_empty())
                    .ok_or(Error::Missing)?;
                let item = scope.variant(tx, store, variant).await?;
                mac.update(&item.product_id.to_be_bytes());
                mac.update(&item.revision.to_be_bytes());
                mac.update(channel.as_bytes());
                let key = Key { location, variant };
                sqlx::query(
                    "SELECT variant_id FROM baskrel_inventory.balances
                     WHERE location_id=$1 AND variant_id=$2 FOR SHARE",
                )
                .bind(location)
                .bind(variant)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(Error::Missing)?;
                let stock = inventory::availability(tx, channel, &[key])
                    .await
                    .map_err(|_| Error::Invalid)?
                    .remove(&key)
                    .ok_or(Error::Missing)?;
                Data::Stock(stock.on_hand.thousandths, stock.available.thousandths)
            }
            Query::Archive { product, revision } | Query::ArchivePreview { product, revision } => {
                let p = scope.product(tx, store, product).await?;
                if p.revision != revision || p.status == catalog::ProductStatus::Archived {
                    return Err(Error::Conflict);
                }
                Data::Archive(Box::new(p))
            }
            Query::GroupedRead { parent } => {
                Data::GroupedRead(scope.grouped(tx, store, parent).await?)
            }
            Query::GroupedPause {
                parent,
                revision,
                scope: expected_scope,
            }
            | Query::GroupedPausePreview {
                parent,
                revision,
                scope: expected_scope,
            } => {
                if scope.binding(key)? != expected_scope {
                    return Err(Error::Missing);
                }
                let graph = scope.grouped(tx, store, parent).await?;
                let root = graph
                    .iter()
                    .find(|item| item.definition.parent_variant_id == parent)
                    .ok_or(Error::Missing)?;
                if !root.active || root.revision != revision {
                    return Err(Error::Conflict);
                }
                Data::GroupedPause(graph)
            }
            Query::GroupedReplace { .. } | Query::GroupedPreview { .. } => {
                return Err(Error::Invalid);
            }
        };
        match &data {
            Data::Rows(text) => mac.update(text.as_bytes()),
            Data::Stock(on_hand, available) => {
                mac.update(&on_hand.to_be_bytes());
                mac.update(&available.to_be_bytes());
            }
            Data::Archive(p) => {
                let terms = (
                    &p.slug,
                    &p.title,
                    &p.description,
                    &p.short_description,
                    &p.purchase_note,
                    &p.tax_class,
                    p.status == catalog::ProductStatus::Published,
                    p.revision,
                );
                mac.update(&serde_json::to_vec(&terms).map_err(|_| Error::Invalid)?);
            }
            Data::Grouped { .. } => return Err(Error::Invalid),
            Data::GroupedRead(graph) | Data::GroupedPause(graph) => {
                mac.update(
                    &serde_json::to_vec(
                        &graph
                            .iter()
                            .map(|g| (&g.definition, g.revision, g.active))
                            .collect::<Vec<_>>(),
                    )
                    .map_err(|_| Error::Invalid)?,
                );
            }
        }
        let command = Command {
            policy: binding.policy_revision,
            projection: mac.finalize().into_bytes().into(),
            ..original.clone()
        };
        Ok(Self {
            command,
            arguments: Vec::new(),
            data,
            now_ms: binding.now_ms,
        })
    }

    pub(super) fn output(&self, command: &Command) -> Result<Output<Grant>, ToolError> {
        if self.command != *command && self.command.alternate().as_ref().ok() != Some(command) {
            return Err(ToolError::Unavailable);
        }
        let quantity = |value: i64| Field::Untrusted {
            source: "inventory",
            text: value.to_string(),
        };
        Ok(match &self.data {
            Data::Rows(text) => Output::from([(
                "catalog_json",
                Field::Untrusted {
                    source: "catalog",
                    text: text.clone(),
                },
            )]),
            Data::Stock(on_hand, available) => Output::from([
                ("on_hand_thousandths", quantity(*on_hand)),
                ("available_thousandths", quantity(*available)),
            ]),
            Data::Archive(p) => Output::from([
                ("product_id", Field::Integer(p.product_id)),
                (
                    "revision",
                    Field::Untrusted {
                        source: "catalog",
                        text: p.revision.to_string(),
                    },
                ),
                (
                    "currently_published",
                    Field::Flag(p.status == catalog::ProductStatus::Published),
                ),
                ("archive", Field::Flag(true)),
            ]),
            Data::Grouped { original, proposed } => {
                let C::ReplaceGrouped { definition, .. } = &proposed.action else {
                    return Err(ToolError::Unavailable);
                };
                let text = serde_json::to_string(definition).map_err(|_| ToolError::Unavailable)?;
                if text.len() > 32_768 {
                    return Err(ToolError::Unavailable);
                }
                Output::from([
                    (
                        "parent_variant_id",
                        Field::Integer(definition.parent_variant_id),
                    ),
                    (
                        "revision",
                        Field::Integer(
                            i64::try_from(original.as_ref().map_or(0, |item| item.revision))
                                .map_err(|_| ToolError::Unavailable)?,
                        ),
                    ),
                    ("creating", Field::Flag(original.is_none())),
                    (
                        "definition_json",
                        Field::Untrusted {
                            source: "catalog",
                            text,
                        },
                    ),
                ])
            }
            Data::GroupedRead(graph) | Data::GroupedPause(graph) => {
                let parent = match command.query {
                    Query::GroupedRead { parent }
                    | Query::GroupedPause { parent, .. }
                    | Query::GroupedPausePreview { parent, .. } => parent,
                    _ => return Err(ToolError::Unavailable),
                };
                let item = graph
                    .iter()
                    .find(|item| item.definition.parent_variant_id == parent)
                    .ok_or(ToolError::Unavailable)?;
                let text =
                    serde_json::to_string(&item.definition).map_err(|_| ToolError::Unavailable)?;
                if text.len() > 32_768 {
                    return Err(ToolError::Unavailable);
                }
                Output::from([
                    ("parent_variant_id", Field::Integer(parent)),
                    (
                        "revision",
                        Field::Integer(
                            i64::try_from(item.revision).map_err(|_| ToolError::Unavailable)?,
                        ),
                    ),
                    ("active", Field::Flag(item.active)),
                    (
                        "definition_json",
                        Field::Untrusted {
                            source: "catalog",
                            text,
                        },
                    ),
                ])
            }
        })
    }

    pub(super) async fn apply(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        command: &Command,
    ) -> Result<Output<Grant>, ToolError> {
        if command != &self.command || actor.store != command.store {
            return Err(ToolError::Unavailable);
        }
        if let Data::Grouped {
            original, proposed, ..
        } = &self.data
        {
            let Query::GroupedReplace {
                parent, revision, ..
            } = command.query
            else {
                return Err(ToolError::Unavailable);
            };
            let C::ReplaceGrouped {
                definition,
                expected_revision,
            } = &proposed.action
            else {
                return Err(ToolError::Unavailable);
            };
            if parent != definition.parent_variant_id
                || original.as_ref().map(|item| item.revision) != revision
                || *expected_revision != revision
                || original.as_ref().is_some_and(|item| !item.active)
            {
                return Err(ToolError::Unavailable);
            }
            catalog::upsert_grouped(
                tx,
                actor.store,
                definition,
                true,
                revision,
                actor.person,
                self.now_ms,
            )
            .await
            .map_err(|_| ToolError::Unavailable)?;
            sqlx::query("DELETE FROM staff_private_inputs WHERE store=$1 AND command=$2")
                .bind(i64::try_from(actor.store).map_err(|_| ToolError::Unavailable)?)
                .bind(i64::try_from(command.id).map_err(|_| ToolError::Unavailable)?)
                .execute(&mut **tx)
                .await
                .map_err(|_| ToolError::Unavailable)?;
        }
        if let Data::GroupedPause(graph) = &self.data {
            let Query::GroupedPause {
                parent, revision, ..
            } = command.query
            else {
                return Err(ToolError::Unavailable);
            };
            let item = graph
                .iter()
                .find(|item| item.definition.parent_variant_id == parent)
                .ok_or(ToolError::Unavailable)?;
            if !item.active || item.revision != revision {
                return Err(ToolError::Unavailable);
            }
            catalog::upsert_grouped(
                tx,
                actor.store,
                &item.definition,
                false,
                Some(revision),
                actor.person,
                self.now_ms,
            )
            .await
            .map_err(|_| ToolError::Unavailable)?;
        }
        if let Data::Archive(p) = &self.data {
            let Query::Archive { product, revision } = command.query else {
                return Err(ToolError::Unavailable);
            };
            let input = catalog::ProductInput {
                product_id: product,
                slug: p.slug.clone(),
                title: p.title.clone(),
                description: p.description.clone(),
                short_description: p.short_description.clone(),
                purchase_note: p.purchase_note.clone(),
                status: catalog::ProductStatus::Archived,
                tax_class: p.tax_class.clone(),
            };
            catalog::upsert_product(
                tx,
                actor.store,
                &input,
                Some(revision),
                actor.person,
                self.now_ms,
            )
            .await
            .map_err(|_| ToolError::Unavailable)?;
        }
        self.output(command)
    }
}

impl Command {
    pub(super) async fn receipt(
        &self,
        tx: &mut Tx<'_>,
        binding: Binding,
        scope: Scope,
        key: &[u8; 32],
    ) -> Result<Self, Error> {
        if self.store != binding.session.actor().store || binding.command_id != Some(self.id) {
            return Err(Error::Conflict);
        }
        match self.query {
            Query::Archive { product, .. } => {
                scope.product(tx, self.store, product).await?;
            }
            Query::GroupedReplace {
                parent,
                scope: expected_scope,
                ..
            }
            | Query::GroupedPause {
                parent,
                scope: expected_scope,
                ..
            } => {
                if scope.binding(key)? != expected_scope {
                    return Err(Error::Missing);
                }
                scope.grouped(tx, self.store, parent).await?;
            }
            _ => return Err(Error::Invalid),
        }
        Ok(Self {
            policy: binding.policy_revision,
            ..self.clone()
        })
    }
}
