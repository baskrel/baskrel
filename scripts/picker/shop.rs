use crate::case;
use baskrel_cart::grouped_basket::{Authorization, Basket, Error, GroupedItem};
use baskrel_catalog::bundle::*;
use baskrel_grouped_picker::*;
use baskrel_orders_postgres::grouped::Sale;
use std::{collections::HashMap, sync::Mutex};

// Keep the example's loose item, tax and stock mapping. Replace its flat box
// with two occurrences of inner variant 5, each with two independent picks.
#[derive(Clone, Copy)]
struct Offer {
    revision: u64,
    price: i64,
}
impl Default for Offer {
    fn default() -> Self {
        Self {
            revision: 1,
            price: 100,
        }
    }
}
impl Offer {
    fn template(self) -> Sale {
        let mut sale = case::sale(1, 2);
        let root = &mut sale.definitions[0];
        let mut inner = root.clone();
        inner.parent_variant_id = 5;
        inner.min_slots = 2;
        inner.max_slots = 2;
        let mut finish = inner.groups[0].clone();
        finish.id = 11;
        inner.groups.push(finish);
        root.pricing = GroupedPricing::Fixed {
            minor: self.price,
            currency: *b"CAD",
        };
        root.min_slots = 2;
        root.max_slots = 2;
        root.groups = vec![SelectionGroup {
            id: 1,
            min_slots: 2,
            max_slots: 2,
            choices: vec![GroupedChoice {
                variant_id: 5,
                max_count: 2,
                target: ChoiceTarget::Grouped,
            }],
        }];
        sale.definitions.push(inner);
        sale.eligible.insert(5);
        sale.remaining[0].1 = 9000;
        let terms = &mut sale.items[0].terms;
        terms.revisions.push((5, 1));
        terms.charges[0].offer_revision = Some((10, self.revision));
        terms.charges[0].price.minor = self.price;
        sale
    }
    fn product(self) -> Product {
        let group = |id: &str, choices| Group {
            id: id.into(),
            label: id.into(),
            progress: String::new(),
            choices,
        };
        let choice = |id: &str| Choice {
            id: id.into(),
            label: id.into(),
            max: 1,
            availability: String::new(),
            groups: vec![],
        };
        let boxes = ["a", "b"].map(|id| {
            Choice {
                groups: ["10", "11"]
                    .map(|g| group(g, vec![choice("2"), choice("3")]))
                    .into(),
                ..choice("5")
            }
            .into_occurrence(id, id)
        });
        Product {
            name: "Pair".into(),
            price: format!("{} cents", self.price),
            details: vec![],
            groups: vec![group("1", boxes.into())],
        }
    }
}

fn decode(rows: &[Selection]) -> Result<GroupedSelection, String> {
    let mut picks = vec![];
    for slot in ["a", "b"] {
        let mut leaves = vec![];
        for group in ["10", "11"] {
            let variant = ["2", "3"]
                .into_iter()
                .find(|v| rows.iter().any(|r| r.path == ["1", slot, group, *v]))
                .ok_or("missing leaf")?;
            leaves.push(GroupPick {
                group_id: group.parse().unwrap(),
                variant_id: variant.parse().unwrap(),
                count: 1,
                nested: None,
            });
        }
        picks.push(GroupPick {
            group_id: 1,
            variant_id: 5,
            count: 1,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 5,
                picks: leaves,
            })),
        });
    }
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks,
    };
    let expected = encode(&selection);
    if rows.len() != expected.len()
        || expected
            .iter()
            .any(|e| !rows.iter().any(|r| r.quantity == 1 && r.path == e.path))
    {
        return Err("invalid placement".into());
    }
    Ok(selection)
}
fn encode(selection: &GroupedSelection) -> Vec<Selection> {
    let mut rows = vec![];
    for (slot, pick) in ["a", "b"].into_iter().zip(&selection.picks) {
        rows.push(Selection {
            path: vec!["1".into(), slot.into()],
            quantity: 1,
        });
        for leaf in &pick.nested.as_ref().unwrap().picks {
            rows.push(Selection {
                path: vec![
                    "1".into(),
                    slot.into(),
                    leaf.group_id.to_string(),
                    leaf.variant_id.to_string(),
                ],
                quantity: 1,
            });
        }
    }
    rows
}

#[derive(Default)]
struct State {
    offer: Offer,
    carts: HashMap<String, Basket>,
    pending: HashMap<(String, String), GroupedItem>,
    next: u32,
}
impl State {
    fn review(&mut self, s: &SessionContext, item: GroupedItem) -> Quote {
        self.next += 1;
        let token = self.next.to_string();
        self.pending.insert((s.0.clone(), token.clone()), item);
        Quote {
            product: self.offer.product(),
            token,
            summary: vec![format!("{} cents", self.offer.price)],
        }
    }
}
#[derive(Default)]
pub struct Shop(Mutex<State>);
impl Shop {
    pub fn change(&self, revision: u64, price: i64) {
        self.0.lock().unwrap().offer = Offer { revision, price };
    }
    pub fn lines(&self, name: &str) -> Vec<GroupedItem> {
        self.0.lock().unwrap().carts[name].lines().to_vec()
    }
    pub fn sale(&self, name: &str) -> Sale {
        let state = self.0.lock().unwrap();
        let mut sale = state.offer.template();
        let basket = &state.carts[name];
        let terms: Vec<_> = basket
            .lines()
            .iter()
            .map(|line| (line.id, sale.items[0].terms.clone()))
            .collect();
        basket
            .review(
                &PreparedGrouped::new(sale.definitions.clone()).unwrap(),
                &terms,
            )
            .unwrap();
        sale.items = basket.lines().to_vec();
        sale.sharing = vec![vec![1, 2]];
        sale
    }
}
impl Host for Shop {
    fn product(&self, _: &SessionContext, id: &str) -> Option<Product> {
        (id == "1").then(|| self.0.lock().unwrap().offer.product())
    }
    fn quote(
        &self,
        s: &SessionContext,
        _: &str,
        entry: Option<&str>,
        rows: &[Selection],
    ) -> Result<Quote, String> {
        let mut state = self.0.lock().unwrap();
        let mut item = state.offer.template().items.remove(0);
        let lines = state.carts.entry(s.0.clone()).or_default().lines();
        item.id = match entry {
            None => lines.len() as u64 + 1,
            Some(value) => {
                lines
                    .iter()
                    .find(|l| l.id.to_string() == value)
                    .ok_or("unknown entry")?
                    .id
            }
        };
        item.selection = decode(rows)?;
        Ok(state.review(s, item))
    }
    fn edit(&self, s: &SessionContext, _: &str, entry: &str) -> Option<Edit> {
        let state = self.0.lock().unwrap();
        let line = state
            .carts
            .get(&s.0)?
            .lines()
            .iter()
            .find(|l| l.id.to_string() == entry)?;
        Some(Edit {
            product: state.offer.product(),
            selections: encode(&line.selection),
        })
    }
    fn commit(&self, s: &SessionContext, _: &str, token: &str) -> CartResult {
        let mut state = self.0.lock().unwrap();
        let Some(mut item) = state.pending.remove(&(s.0.clone(), token.into())) else {
            return CartResult::Conflict("unknown review".into());
        };
        let authority = Authorization {
            selection: item.selection.clone(),
            units: 1,
            terms: item.terms.clone(),
        };
        let mut live = state.offer.template();
        item.terms = live.items.remove(0).terms;
        let catalog = PreparedGrouped::new(live.definitions).unwrap();
        let basket = state.carts.get_mut(&s.0).unwrap();
        match basket.put_authorized(&catalog, item.clone(), Some(&authority), true) {
            Ok(id) => CartResult::Applied {
                entry: id.to_string(),
                summary: "Saved".into(),
            },
            Err(Error::Stale(_)) => CartResult::Changed {
                previous: format!("{} cents", authority.terms.charges[0].price.minor),
                selections: encode(&item.selection),
                entry: Some(item.id.to_string()),
                review: state.review(s, item),
            },
            Err(e) => panic!("{e:?}"),
        }
    }
}
