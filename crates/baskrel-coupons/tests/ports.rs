use baskrel_coupons::allocation::{
    AllocationError, DenyAllGiftCardAllocator, GiftCardAllocationItem, GiftCardAllocationReceipt,
    GiftCardAllocationRequest, GiftCardAllocationTransition, GiftCardAllocator,
    GiftCardItemReceipt, GiftCardRefundItem, GiftCardRefundReceipt, GiftCardRefundRequest,
};
use baskrel_coupons::usage::{
    CouponUsageReceipt, CouponUsageRequest, CouponUsageStore, CouponUsageTransition,
    DenyAllCouponUsage, DenyAllTierSchedules, DiscountCandidateSnapshot, RuleSnapshot,
    TierScheduleStore, UsageError, UsageState,
};
use baskrel_coupons::{Benefit, Rule, State};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = pin!(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("test future returned Pending unexpectedly"),
    }
}

fn valid_usage_request() -> CouponUsageRequest {
    CouponUsageRequest {
        store: 1,
        order_id: 10,
        coupon_id: 42,
        customer_id: Some(9),
        expected_rule_revision: Some(3),
        request_key: "order-10-coupon-reserve".to_string(),
        at_ms: 1_700_000_000_000,
    }
}

fn valid_usage_transition() -> CouponUsageTransition {
    CouponUsageTransition {
        store: 1,
        order_id: 10,
        coupon_id: 42,
        request_key: "order-10-coupon-commit".to_string(),
        at_ms: 1_700_000_000_500,
    }
}

fn digest(byte: u8) -> [u8; 32] {
    [byte; 32]
}

fn valid_allocation_request() -> GiftCardAllocationRequest {
    GiftCardAllocationRequest {
        store: 1,
        order_id: 10,
        currency: *b"CAD",
        request_key: "order-10-gc-reserve".to_string(),
        items: vec![GiftCardAllocationItem {
            digest: digest(0x11),
            amount_minor: 500,
        }],
        at_ms: 1_700_000_000_000,
    }
}

#[derive(Clone, Debug)]
struct UsageRecord {
    coupon_id: u64,
    state: UsageState,
}

#[derive(Clone, Debug)]
struct FakeCard {
    card_id: u64,
    currency: [u8; 3],
    balance_minor: i64,
    held_minor: i64,
    expires_at_ms: Option<i64>,
}

#[derive(Clone, Debug)]
struct AllocationEntry {
    digest: [u8; 32],
    amount_minor: i64,
    refunded_minor: i64,
    state: State,
}

#[derive(Clone, Debug)]
struct AllocationRecord {
    currency: [u8; 3],
    entries: Vec<AllocationEntry>,
}

type TierScheduleKey = (u64, u64, [u8; 3]);
type TierScheduleMap =
    BTreeMap<TierScheduleKey, Vec<baskrel_coupons::tier::TierDiscountRule<[u8; 3]>>>;

#[derive(Default)]
struct FakeTx {
    usage: BTreeMap<(u64, u64), UsageRecord>,
    usage_requests: BTreeMap<(u64, String), (u64, u64)>,
    rules: BTreeMap<(u64, u64), RuleSnapshot<[u8; 3]>>,
    tier_schedules: TierScheduleMap,
    cards: BTreeMap<(u64, [u8; 32]), FakeCard>,
    allocations: BTreeMap<(u64, u64), AllocationRecord>,
    allocation_requests: BTreeMap<(u64, String), (u64, Vec<GiftCardAllocationItem>)>,
    refunds: BTreeMap<(u64, u64), (u64, [u8; 32], i64)>,
}

struct InMemoryCouponUsage;

impl CouponUsageStore<FakeTx> for InMemoryCouponUsage {
    async fn reserve_usage(
        &self,
        tx: &mut FakeTx,
        request: &CouponUsageRequest,
    ) -> Result<CouponUsageReceipt, UsageError> {
        request.validate()?;
        let req_key = (request.store, request.request_key.clone());
        if let Some(&(order_id, coupon_id)) = tx.usage_requests.get(&req_key) {
            if order_id != request.order_id || coupon_id != request.coupon_id {
                return Err(UsageError::Conflict);
            }
            let record = tx
                .usage
                .get(&(request.store, request.order_id))
                .ok_or(UsageError::Missing)?;
            return Ok(CouponUsageReceipt {
                coupon_id: record.coupon_id,
                state: record.state,
                replayed: true,
            });
        }
        let order_key = (request.store, request.order_id);
        if tx.usage.contains_key(&order_key) {
            return Err(UsageError::Conflict);
        }
        tx.usage_requests
            .insert(req_key, (request.order_id, request.coupon_id));
        tx.usage.insert(
            order_key,
            UsageRecord {
                coupon_id: request.coupon_id,
                state: UsageState::Reserved,
            },
        );
        Ok(CouponUsageReceipt {
            coupon_id: request.coupon_id,
            state: UsageState::Reserved,
            replayed: false,
        })
    }

    async fn commit_usage(
        &self,
        tx: &mut FakeTx,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition.validate()?;
        let record = tx
            .usage
            .get_mut(&(transition.store, transition.order_id))
            .ok_or(UsageError::Missing)?;
        if record.coupon_id != transition.coupon_id {
            return Err(UsageError::Conflict);
        }
        if record.state == UsageState::Committed {
            return Ok(CouponUsageReceipt {
                coupon_id: record.coupon_id,
                state: record.state,
                replayed: true,
            });
        }
        if record.state != UsageState::Reserved {
            return Err(UsageError::Conflict);
        }
        record.state = UsageState::Committed;
        Ok(CouponUsageReceipt {
            coupon_id: record.coupon_id,
            state: record.state,
            replayed: false,
        })
    }

    async fn release_usage(
        &self,
        tx: &mut FakeTx,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition.validate()?;
        let record = tx
            .usage
            .get_mut(&(transition.store, transition.order_id))
            .ok_or(UsageError::Missing)?;
        if record.coupon_id != transition.coupon_id {
            return Err(UsageError::Conflict);
        }
        if record.state == UsageState::Released {
            return Ok(CouponUsageReceipt {
                coupon_id: record.coupon_id,
                state: record.state,
                replayed: true,
            });
        }
        if record.state != UsageState::Reserved {
            return Err(UsageError::Conflict);
        }
        record.state = UsageState::Released;
        Ok(CouponUsageReceipt {
            coupon_id: record.coupon_id,
            state: record.state,
            replayed: false,
        })
    }

    async fn load_usage(
        &self,
        tx: &mut FakeTx,
        store: u64,
        order_id: u64,
    ) -> Result<Option<CouponUsageReceipt>, UsageError> {
        Ok(tx
            .usage
            .get(&(store, order_id))
            .map(|record| CouponUsageReceipt {
                coupon_id: record.coupon_id,
                state: record.state,
                replayed: false,
            }))
    }

    async fn load_rule(
        &self,
        tx: &mut FakeTx,
        store: u64,
        coupon_id: u64,
        currency: [u8; 3],
    ) -> Result<Option<RuleSnapshot<[u8; 3]>>, UsageError> {
        if store == 0 || coupon_id == 0 || !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(UsageError::Invalid);
        }
        let Some(snapshot) = tx.rules.get(&(store, coupon_id)) else {
            return Ok(None);
        };
        if snapshot.rule.currency != currency {
            return Err(UsageError::Conflict);
        }
        Ok(Some(snapshot.clone()))
    }

    async fn load_discount_candidates(
        &self,
        tx: &mut FakeTx,
        store: u64,
        manual_coupon_id: Option<u64>,
        company_id: Option<u64>,
        currency: [u8; 3],
    ) -> Result<DiscountCandidateSnapshot, UsageError> {
        if store == 0 || !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(UsageError::Invalid);
        }
        let manual_rule = match manual_coupon_id {
            None => None,
            Some(id) => self.load_rule(tx, store, id, currency).await?,
        };
        let tier_schedules = match company_id {
            None => Vec::new(),
            Some(cid) => {
                if cid == 0 {
                    return Err(UsageError::Invalid);
                }
                tx.tier_schedules
                    .get(&(store, cid, currency))
                    .cloned()
                    .unwrap_or_default()
            }
        };
        Ok(DiscountCandidateSnapshot {
            manual_rule,
            tier_schedules,
        })
    }
}

struct InMemoryGiftCardAllocator;

impl InMemoryGiftCardAllocator {
    fn build_receipt(
        tx: &FakeTx,
        store: u64,
        entries: &[AllocationEntry],
        replayed: bool,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        let mut allocations = Vec::with_capacity(entries.len());
        for entry in entries {
            let card = tx
                .cards
                .get(&(store, entry.digest))
                .ok_or(AllocationError::Missing)?;
            allocations.push(GiftCardItemReceipt {
                card_id: card.card_id,
                digest: entry.digest,
                amount_minor: entry.amount_minor,
                state: entry.state,
                balance_minor: card.balance_minor,
                available_minor: card.balance_minor - card.held_minor,
                replayed,
            });
        }
        Ok(GiftCardAllocationReceipt {
            allocations,
            replayed,
        })
    }

    fn finish(
        tx: &mut FakeTx,
        transition: &GiftCardAllocationTransition,
        target: State,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        transition.validate()?;
        let mut sorted = transition.items.clone();
        sorted.sort_by_key(|item| item.digest);
        let record = tx
            .allocations
            .get_mut(&(transition.store, transition.order_id))
            .ok_or(AllocationError::Missing)?;
        if record.currency != transition.currency {
            return Err(AllocationError::CurrencyMismatch);
        }
        if record.entries.len() != sorted.len()
            || record.entries.iter().zip(&sorted).any(|(entry, item)| {
                entry.digest != item.digest || entry.amount_minor != item.amount_minor
            })
        {
            return Err(AllocationError::Conflict);
        }
        if record.entries.iter().all(|entry| entry.state == target) {
            let entries = record.entries.clone();
            return Self::build_receipt(tx, transition.store, &entries, true);
        }
        if record
            .entries
            .iter()
            .any(|entry| entry.state != State::Held)
        {
            return Err(AllocationError::Conflict);
        }
        for entry in &mut record.entries {
            let card = tx
                .cards
                .get_mut(&(transition.store, entry.digest))
                .ok_or(AllocationError::Missing)?;
            card.held_minor -= entry.amount_minor;
            if target == State::Captured {
                card.balance_minor -= entry.amount_minor;
            }
            entry.state = target;
        }
        let entries = record.entries.clone();
        Self::build_receipt(tx, transition.store, &entries, false)
    }
}

impl GiftCardAllocator<FakeTx> for InMemoryGiftCardAllocator {
    async fn reserve_allocations(
        &self,
        tx: &mut FakeTx,
        request: &GiftCardAllocationRequest,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        let sorted = request.sorted_items()?;
        let req_key = (request.store, request.request_key.clone());
        if let Some((order_id, prev_items)) = tx.allocation_requests.get(&req_key) {
            if *order_id != request.order_id || *prev_items != sorted {
                return Err(AllocationError::Conflict);
            }
            let entries = tx
                .allocations
                .get(&(request.store, request.order_id))
                .ok_or(AllocationError::Missing)?
                .entries
                .clone();
            return Self::build_receipt(tx, request.store, &entries, true);
        }
        if tx
            .allocations
            .contains_key(&(request.store, request.order_id))
        {
            return Err(AllocationError::Conflict);
        }
        for item in &sorted {
            let card = tx
                .cards
                .get(&(request.store, item.digest))
                .ok_or(AllocationError::Missing)?;
            if card.currency != request.currency {
                return Err(AllocationError::CurrencyMismatch);
            }
            if card.expires_at_ms.is_some_and(|end| request.at_ms >= end) {
                return Err(AllocationError::Expired);
            }
            if item.amount_minor > card.balance_minor - card.held_minor {
                return Err(AllocationError::Insufficient);
            }
        }
        let mut entries = Vec::with_capacity(sorted.len());
        for item in &sorted {
            let card = tx
                .cards
                .get_mut(&(request.store, item.digest))
                .ok_or(AllocationError::Missing)?;
            card.held_minor += item.amount_minor;
            entries.push(AllocationEntry {
                digest: item.digest,
                amount_minor: item.amount_minor,
                refunded_minor: 0,
                state: State::Held,
            });
        }
        tx.allocation_requests
            .insert(req_key, (request.order_id, sorted));
        tx.allocations.insert(
            (request.store, request.order_id),
            AllocationRecord {
                currency: request.currency,
                entries: entries.clone(),
            },
        );
        Self::build_receipt(tx, request.store, &entries, false)
    }

    async fn capture_allocations(
        &self,
        tx: &mut FakeTx,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        Self::finish(tx, transition, State::Captured)
    }

    async fn release_allocations(
        &self,
        tx: &mut FakeTx,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        Self::finish(tx, transition, State::Released)
    }

    async fn refund_allocation(
        &self,
        tx: &mut FakeTx,
        request: &GiftCardRefundRequest,
    ) -> Result<GiftCardRefundReceipt, AllocationError> {
        request.validate()?;
        let refund_key = (request.store, request.item.refund_id);
        if let Some(&(order_id, prev_digest, prev_amount)) = tx.refunds.get(&refund_key) {
            if order_id != request.order_id
                || prev_digest != request.item.digest
                || prev_amount != request.item.amount_minor
            {
                return Err(AllocationError::Conflict);
            }
            let record = tx
                .allocations
                .get(&(request.store, request.order_id))
                .ok_or(AllocationError::Missing)?;
            let entry = record
                .entries
                .iter()
                .find(|entry| entry.digest == request.item.digest)
                .ok_or(AllocationError::Missing)?;
            let card = tx
                .cards
                .get(&(request.store, request.item.digest))
                .ok_or(AllocationError::Missing)?;
            return Ok(GiftCardRefundReceipt {
                card_id: card.card_id,
                digest: request.item.digest,
                refund_id: request.item.refund_id,
                refunded_minor: entry.refunded_minor,
                balance_minor: card.balance_minor,
                available_minor: card.balance_minor - card.held_minor,
                replayed: true,
            });
        }
        let record = tx
            .allocations
            .get_mut(&(request.store, request.order_id))
            .ok_or(AllocationError::Missing)?;
        if record.currency != request.currency {
            return Err(AllocationError::CurrencyMismatch);
        }
        let entry = record
            .entries
            .iter_mut()
            .find(|entry| entry.digest == request.item.digest)
            .ok_or(AllocationError::Missing)?;
        if entry.state != State::Captured {
            return Err(AllocationError::Conflict);
        }
        let card = tx
            .cards
            .get_mut(&(request.store, request.item.digest))
            .ok_or(AllocationError::Missing)?;
        if card.expires_at_ms.is_some_and(|end| request.at_ms >= end) {
            return Err(AllocationError::Expired);
        }
        if request.item.amount_minor > entry.amount_minor - entry.refunded_minor {
            return Err(AllocationError::Insufficient);
        }
        entry.refunded_minor += request.item.amount_minor;
        card.balance_minor += request.item.amount_minor;
        let receipt = GiftCardRefundReceipt {
            card_id: card.card_id,
            digest: request.item.digest,
            refund_id: request.item.refund_id,
            refunded_minor: entry.refunded_minor,
            balance_minor: card.balance_minor,
            available_minor: card.balance_minor - card.held_minor,
            replayed: false,
        };
        tx.refunds.insert(
            refund_key,
            (
                request.order_id,
                request.item.digest,
                request.item.amount_minor,
            ),
        );
        Ok(receipt)
    }

    async fn load_allocations(
        &self,
        tx: &mut FakeTx,
        store: u64,
        order_id: u64,
    ) -> Result<Option<GiftCardAllocationReceipt>, AllocationError> {
        let Some(entries) = tx
            .allocations
            .get(&(store, order_id))
            .map(|record| record.entries.clone())
        else {
            return Ok(None);
        };
        Self::build_receipt(tx, store, &entries, false).map(Some)
    }
}

#[test]
fn coupon_usage_request_validation_and_deny_all_defaults() {
    let valid_customer = valid_usage_request();
    assert_eq!(valid_customer.validate(), Ok(()));

    let valid_guest = CouponUsageRequest {
        customer_id: None,
        ..valid_usage_request()
    };
    assert_eq!(valid_guest.validate(), Ok(()));

    let bad_requests = [
        CouponUsageRequest {
            store: 0,
            ..valid_usage_request()
        },
        CouponUsageRequest {
            order_id: 0,
            ..valid_usage_request()
        },
        CouponUsageRequest {
            coupon_id: 0,
            ..valid_usage_request()
        },
        CouponUsageRequest {
            customer_id: Some(0),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            expected_rule_revision: Some(0),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            request_key: String::new(),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            request_key: "   ".to_string(),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            request_key: " padded ".to_string(),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            request_key: "bad\nkey".to_string(),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            request_key: "k".repeat(129),
            ..valid_usage_request()
        },
        CouponUsageRequest {
            at_ms: 0,
            ..valid_usage_request()
        },
        CouponUsageRequest {
            at_ms: -5,
            ..valid_usage_request()
        },
    ];
    for req in bad_requests {
        assert_eq!(req.validate(), Err(UsageError::Invalid), "req={req:?}");
    }

    let valid_transition = valid_usage_transition();
    assert_eq!(valid_transition.validate(), Ok(()));
    assert_eq!(
        CouponUsageTransition {
            request_key: "bad\tkey".to_string(),
            ..valid_usage_transition()
        }
        .validate(),
        Err(UsageError::Invalid)
    );

    let max_len_key = CouponUsageRequest {
        request_key: "k".repeat(128),
        ..valid_usage_request()
    };
    assert_eq!(max_len_key.validate(), Ok(()));

    let deny = DenyAllCouponUsage;
    let mut tx = FakeTx::default();
    assert_eq!(
        block_on(deny.reserve_usage(&mut tx, &valid_customer)),
        Err(UsageError::Unavailable)
    );
    assert_eq!(
        block_on(deny.commit_usage(&mut tx, &valid_transition)),
        Err(UsageError::Unavailable)
    );
    assert_eq!(
        block_on(deny.release_usage(&mut tx, &valid_transition)),
        Err(UsageError::Unavailable)
    );
    assert_eq!(block_on(deny.load_usage(&mut tx, 1, 10)), Ok(None));
    assert_eq!(
        block_on(deny.load_rule(&mut tx, 1, 42, *b"CAD")),
        Err(UsageError::Unavailable)
    );
    assert_eq!(
        block_on(deny.load_discount_candidates(&mut tx, 1, Some(42), Some(50), *b"CAD")),
        Err(UsageError::Unavailable)
    );
    assert_eq!(
        block_on(deny.load_active_tier_schedules(&mut tx, 1, 50, *b"CAD")),
        Err(UsageError::Unavailable)
    );
}

#[test]
fn gift_card_allocation_validates_sorts_dedups_and_redacts_debug() {
    let invalid_cases = [
        GiftCardAllocationRequest {
            items: vec![],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            items: vec![GiftCardAllocationItem {
                digest: [0u8; 32],
                amount_minor: 100,
            }],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            items: vec![
                GiftCardAllocationItem {
                    digest: digest(0x22),
                    amount_minor: 100,
                },
                GiftCardAllocationItem {
                    digest: digest(0x22),
                    amount_minor: 50,
                },
            ],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            items: vec![GiftCardAllocationItem {
                digest: digest(0x22),
                amount_minor: 0,
            }],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            items: vec![GiftCardAllocationItem {
                digest: digest(0x22),
                amount_minor: -1,
            }],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            items: vec![
                GiftCardAllocationItem {
                    digest: digest(0x22),
                    amount_minor: i64::MAX,
                },
                GiftCardAllocationItem {
                    digest: digest(0x33),
                    amount_minor: 1,
                },
            ],
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            currency: *b"cad",
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            request_key: "   ".to_string(),
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            request_key: "bad\nkey".to_string(),
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            request_key: "k".repeat(129),
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            store: 0,
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            order_id: 0,
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            at_ms: 0,
            ..valid_allocation_request()
        },
        GiftCardAllocationRequest {
            at_ms: -1,
            ..valid_allocation_request()
        },
    ];
    for req in invalid_cases {
        assert!(req.validate().is_err(), "expected invalid: {req:?}");
        assert!(req.sorted_items().is_err(), "expected invalid: {req:?}");
    }

    let dup_req = GiftCardAllocationRequest {
        items: vec![
            GiftCardAllocationItem {
                digest: digest(0x22),
                amount_minor: 100,
            },
            GiftCardAllocationItem {
                digest: digest(0x22),
                amount_minor: 50,
            },
        ],
        ..valid_allocation_request()
    };
    assert_eq!(dup_req.sorted_items(), Err(AllocationError::DuplicateCard));

    let item_a = GiftCardAllocationItem {
        digest: digest(0x0a),
        amount_minor: 300,
    };
    let item_b = GiftCardAllocationItem {
        digest: digest(0x0b),
        amount_minor: 700,
    };
    let unsorted = GiftCardAllocationRequest {
        items: vec![item_b, item_a],
        ..valid_allocation_request()
    };
    assert_eq!(unsorted.sorted_items(), Ok(vec![item_a, item_b]));

    let secret_digest = digest(0xab);
    let alloc_item = GiftCardAllocationItem {
        digest: secret_digest,
        amount_minor: 500,
    };
    let refund_item = GiftCardRefundItem {
        digest: secret_digest,
        refund_id: 3,
        amount_minor: 200,
    };
    let item_receipt = GiftCardItemReceipt {
        card_id: 7,
        digest: secret_digest,
        amount_minor: 500,
        state: State::Held,
        balance_minor: 1000,
        available_minor: 500,
        replayed: false,
    };
    let refund_receipt = GiftCardRefundReceipt {
        card_id: 7,
        digest: secret_digest,
        refund_id: 3,
        refunded_minor: 200,
        balance_minor: 700,
        available_minor: 700,
        replayed: false,
    };

    for rendered in [
        format!("{alloc_item:?}"),
        format!("{refund_item:?}"),
        format!("{item_receipt:?}"),
        format!("{refund_receipt:?}"),
    ] {
        assert!(
            rendered.contains("<redacted>"),
            "missing marker: {rendered}"
        );
        assert!(!rendered.contains("abab"), "leaked hex run: {rendered}");
        assert!(
            !rendered.contains("ABAB"),
            "leaked upper hex run: {rendered}"
        );
        assert!(!rendered.contains("0xab"), "leaked hex byte: {rendered}");
        assert!(!rendered.contains("171"), "leaked decimal byte: {rendered}");
    }

    let valid_transition = GiftCardAllocationTransition {
        store: 1,
        order_id: 10,
        currency: *b"CAD",
        request_key: "order-10-gc-capture".to_string(),
        items: vec![item_a],
        at_ms: 1_700_000_000_500,
    };
    assert_eq!(valid_transition.validate(), Ok(()));

    let valid_refund = GiftCardRefundRequest {
        store: 1,
        order_id: 10,
        currency: *b"CAD",
        request_key: "order-10-gc-refund-3".to_string(),
        item: refund_item,
        at_ms: 1_700_000_001_000,
    };
    assert_eq!(valid_refund.validate(), Ok(()));
    assert_eq!(
        GiftCardRefundRequest {
            item: GiftCardRefundItem {
                refund_id: 0,
                ..refund_item
            },
            ..valid_refund.clone()
        }
        .validate(),
        Err(AllocationError::Invalid)
    );

    let deny = DenyAllGiftCardAllocator;
    let mut tx = FakeTx::default();
    assert_eq!(
        block_on(deny.reserve_allocations(&mut tx, &unsorted)),
        Err(AllocationError::Unavailable)
    );
    assert_eq!(
        block_on(deny.capture_allocations(&mut tx, &valid_transition)),
        Err(AllocationError::Unavailable)
    );
    assert_eq!(
        block_on(deny.release_allocations(&mut tx, &valid_transition)),
        Err(AllocationError::Unavailable)
    );
    assert_eq!(
        block_on(deny.refund_allocation(&mut tx, &valid_refund)),
        Err(AllocationError::Unavailable)
    );
    assert_eq!(block_on(deny.load_allocations(&mut tx, 1, 10)), Ok(None));
}

#[test]
fn in_memory_fakes_implement_full_lifecycle_and_replay() {
    let mut tx = FakeTx::default();
    let coupons = InMemoryCouponUsage;
    let cards = InMemoryGiftCardAllocator;

    let d_a = digest(0x0a);
    let d_b = digest(0x0b);
    tx.cards.insert(
        (1, d_a),
        FakeCard {
            card_id: 101,
            currency: *b"CAD",
            balance_minor: 1000,
            held_minor: 0,
            expires_at_ms: None,
        },
    );
    tx.cards.insert(
        (1, d_b),
        FakeCard {
            card_id: 102,
            currency: *b"CAD",
            balance_minor: 1500,
            held_minor: 0,
            expires_at_ms: None,
        },
    );

    // Coupon reserve -> replay -> conflict -> commit -> replay -> release blocked.
    let c_req = valid_usage_request();
    assert_eq!(block_on(coupons.load_usage(&mut tx, 1, 10)), Ok(None));
    assert_eq!(
        block_on(coupons.reserve_usage(&mut tx, &c_req)),
        Ok(CouponUsageReceipt {
            coupon_id: 42,
            state: UsageState::Reserved,
            replayed: false,
        })
    );
    assert_eq!(
        block_on(coupons.reserve_usage(&mut tx, &c_req)),
        Ok(CouponUsageReceipt {
            coupon_id: 42,
            state: UsageState::Reserved,
            replayed: true,
        })
    );
    assert_eq!(
        block_on(coupons.reserve_usage(
            &mut tx,
            &CouponUsageRequest {
                coupon_id: 99,
                ..c_req.clone()
            }
        )),
        Err(UsageError::Conflict)
    );
    let c_commit = valid_usage_transition();
    assert_eq!(
        block_on(coupons.commit_usage(&mut tx, &c_commit)),
        Ok(CouponUsageReceipt {
            coupon_id: 42,
            state: UsageState::Committed,
            replayed: false,
        })
    );
    assert_eq!(
        block_on(coupons.commit_usage(&mut tx, &c_commit)),
        Ok(CouponUsageReceipt {
            coupon_id: 42,
            state: UsageState::Committed,
            replayed: true,
        })
    );
    assert_eq!(
        block_on(coupons.release_usage(&mut tx, &c_commit)),
        Err(UsageError::Conflict)
    );

    // Coupon reserve -> release -> commit blocked (no reopen).
    let c_req_2 = CouponUsageRequest {
        order_id: 11,
        request_key: "order-11-coupon-reserve".to_string(),
        ..valid_usage_request()
    };
    let c_tx_2 = CouponUsageTransition {
        order_id: 11,
        request_key: "order-11-coupon-release".to_string(),
        ..valid_usage_transition()
    };
    assert!(block_on(coupons.reserve_usage(&mut tx, &c_req_2)).is_ok());
    assert_eq!(
        block_on(coupons.release_usage(&mut tx, &c_tx_2)),
        Ok(CouponUsageReceipt {
            coupon_id: 42,
            state: UsageState::Released,
            replayed: false,
        })
    );
    assert_eq!(
        block_on(coupons.commit_usage(&mut tx, &c_tx_2)),
        Err(UsageError::Conflict)
    );

    // Gift card reserve (unsorted) -> replay -> conflict -> capture -> replay -> release blocked.
    let item_a = GiftCardAllocationItem {
        digest: d_a,
        amount_minor: 400,
    };
    let item_b = GiftCardAllocationItem {
        digest: d_b,
        amount_minor: 600,
    };
    let g_req = GiftCardAllocationRequest {
        items: vec![item_b, item_a],
        ..valid_allocation_request()
    };
    let reserved = block_on(cards.reserve_allocations(&mut tx, &g_req)).unwrap();
    assert!(!reserved.replayed);
    assert_eq!(
        reserved
            .allocations
            .iter()
            .map(|a| (a.card_id, a.state, a.balance_minor, a.available_minor))
            .collect::<Vec<_>>(),
        vec![(101, State::Held, 1000, 600), (102, State::Held, 1500, 900),]
    );
    let replayed = block_on(cards.reserve_allocations(&mut tx, &g_req)).unwrap();
    assert!(replayed.replayed);
    assert_eq!(
        block_on(cards.reserve_allocations(
            &mut tx,
            &GiftCardAllocationRequest {
                items: vec![
                    GiftCardAllocationItem {
                        digest: d_a,
                        amount_minor: 401,
                    },
                    item_b,
                ],
                ..g_req.clone()
            }
        )),
        Err(AllocationError::Conflict)
    );

    let g_tx = GiftCardAllocationTransition {
        store: 1,
        order_id: 10,
        currency: *b"CAD",
        request_key: "order-10-gc-capture".to_string(),
        items: vec![item_a, item_b],
        at_ms: 1_700_000_000_500,
    };
    let captured = block_on(cards.capture_allocations(&mut tx, &g_tx)).unwrap();
    assert!(!captured.replayed);
    assert_eq!(captured.allocations[0].balance_minor, 600);
    assert_eq!(captured.allocations[1].balance_minor, 900);
    assert!(
        block_on(cards.capture_allocations(&mut tx, &g_tx))
            .unwrap()
            .replayed
    );
    assert_eq!(
        block_on(cards.release_allocations(&mut tx, &g_tx)),
        Err(AllocationError::Conflict)
    );

    // Consecutive partial refunds report cumulative refunded_minor, including on retry.
    let refund_req = GiftCardRefundRequest {
        store: 1,
        order_id: 10,
        currency: *b"CAD",
        request_key: "order-10-gc-refund-1".to_string(),
        item: GiftCardRefundItem {
            digest: d_a,
            refund_id: 1,
            amount_minor: 150,
        },
        at_ms: 1_700_000_001_000,
    };
    let refunded = block_on(cards.refund_allocation(&mut tx, &refund_req)).unwrap();
    assert_eq!(
        refunded,
        GiftCardRefundReceipt {
            card_id: 101,
            digest: d_a,
            refund_id: 1,
            refunded_minor: 150,
            balance_minor: 750,
            available_minor: 750,
            replayed: false,
        }
    );
    let second_refund = block_on(cards.refund_allocation(
        &mut tx,
        &GiftCardRefundRequest {
            request_key: "order-10-gc-refund-2".to_string(),
            item: GiftCardRefundItem {
                refund_id: 2,
                amount_minor: 100,
                ..refund_req.item
            },
            ..refund_req.clone()
        },
    ))
    .unwrap();
    assert_eq!(
        second_refund,
        GiftCardRefundReceipt {
            card_id: 101,
            digest: d_a,
            refund_id: 2,
            refunded_minor: 250,
            balance_minor: 850,
            available_minor: 850,
            replayed: false,
        }
    );
    assert_eq!(
        block_on(cards.refund_allocation(&mut tx, &refund_req)),
        Ok(GiftCardRefundReceipt {
            refund_id: 1,
            refunded_minor: 250,
            balance_minor: 850,
            available_minor: 850,
            replayed: true,
            ..refunded
        })
    );
    assert_eq!(
        block_on(cards.refund_allocation(
            &mut tx,
            &GiftCardRefundRequest {
                request_key: "order-10-gc-refund-3".to_string(),
                item: GiftCardRefundItem {
                    refund_id: 3,
                    amount_minor: 151,
                    ..refund_req.item
                },
                ..refund_req.clone()
            }
        )),
        Err(AllocationError::Insufficient)
    );

    // Reserve -> release -> capture blocked (no reopen).
    let g_req_2 = GiftCardAllocationRequest {
        order_id: 12,
        request_key: "order-12-gc-reserve".to_string(),
        items: vec![GiftCardAllocationItem {
            digest: d_a,
            amount_minor: 200,
        }],
        ..valid_allocation_request()
    };
    let g_tx_2 = GiftCardAllocationTransition {
        store: 1,
        order_id: 12,
        currency: *b"CAD",
        request_key: "order-12-gc-release".to_string(),
        items: g_req_2.items.clone(),
        at_ms: 1_700_000_001_500,
    };
    assert!(block_on(cards.reserve_allocations(&mut tx, &g_req_2)).is_ok());
    let released = block_on(cards.release_allocations(&mut tx, &g_tx_2)).unwrap();
    assert_eq!(released.allocations[0].state, State::Released);
    assert_eq!(released.allocations[0].available_minor, 850);
    assert_eq!(
        block_on(cards.capture_allocations(&mut tx, &g_tx_2)),
        Err(AllocationError::Conflict)
    );
    assert!(
        block_on(cards.load_allocations(&mut tx, 1, 12))
            .unwrap()
            .is_some()
    );
    assert_eq!(block_on(cards.load_allocations(&mut tx, 1, 999)), Ok(None));

    // Coupon load_rule validates identifiers, currency, missing rows, and returns stored snapshots.
    let rule = Rule::new(42, *b"CAD", Benefit::Percent(1_000));
    let snapshot = RuleSnapshot {
        rule: rule.clone(),
        revision: 3,
        active: true,
    };
    tx.rules.insert((1, 42), snapshot.clone());
    assert_eq!(
        block_on(coupons.load_rule(&mut tx, 1, 42, *b"CAD")),
        Ok(Some(snapshot.clone()))
    );
    assert_eq!(
        block_on(coupons.load_rule(&mut tx, 1, 99, *b"CAD")),
        Ok(None)
    );
    assert_eq!(
        block_on(coupons.load_rule(&mut tx, 1, 42, *b"USD")),
        Err(UsageError::Conflict)
    );
    assert_eq!(
        block_on(coupons.load_rule(&mut tx, 0, 42, *b"CAD")),
        Err(UsageError::Invalid)
    );
    assert_eq!(
        block_on(coupons.load_rule(&mut tx, 1, 42, *b"cad")),
        Err(UsageError::Invalid)
    );
    assert_eq!(
        block_on(DenyAllTierSchedules.load_active_tier_schedules(&mut tx, 1, 50, *b"CAD")),
        Err(UsageError::Unavailable)
    );
    assert_eq!(
        block_on(coupons.load_discount_candidates(&mut tx, 1, Some(42), None, *b"CAD")),
        Ok(DiscountCandidateSnapshot {
            manual_rule: Some(snapshot),
            tier_schedules: Vec::new(),
        })
    );
    assert_eq!(
        block_on(coupons.load_discount_candidates(&mut tx, 1, Some(42), None, *b"USD")),
        Err(UsageError::Conflict)
    );
    assert_eq!(
        block_on(coupons.load_discount_candidates(&mut tx, 1, None, Some(0), *b"CAD")),
        Err(UsageError::Invalid)
    );
}
