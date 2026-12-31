//! Adapt a selected set of pre-policy tools. Only scalar identifiers, page
//! boundaries, revisions and a keyed commitment to the view survive a request.
use super::*;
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

    fn domain(&self) -> Domain {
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
                return Domain::Inventory(StockCommand {
                    store,
                    key: Key { location, variant },
                });
            }
        };
        Domain::Catalog(CatalogCommand { store, action })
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
    if *action == ARCHIVE[0] {
        &*ARCHIVE
    } else {
        std::slice::from_ref(action)
    }
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self.domain() {
            Domain::Catalog(c) => Grant::Catalog(c.permission()),
            Domain::Inventory(c) => Grant::Inventory(c.permission()),
        }
    }
    fn target(&self) -> u64 {
        match self.domain() {
            Domain::Catalog(c) => c.target(),
            Domain::Inventory(c) => c.target(),
        }
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((self.policy, effects(&self.effect)))
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        match self.domain() {
            Domain::Catalog(c) => {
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
            Domain::Inventory(c) => c.in_scope(
                actor,
                &grants
                    .iter()
                    .filter_map(|g| match g {
                        Grant::Inventory(p) => Some(*p),
                        _ => None,
                    })
                    .collect(),
            ),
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
    ) -> Result<Self, Error> {
        let Query::Archive { product, .. } = self.query else {
            return Err(Error::Invalid);
        };
        if self.store != binding.session.actor().store || binding.command_id != Some(self.id) {
            return Err(Error::Conflict);
        }
        scope.product(tx, self.store, product).await?;
        Ok(Self {
            policy: binding.policy_revision,
            ..self.clone()
        })
    }
}
