//! Ten servers on one database holding, transferring, committing, releasing, sweeping and
//! adjusting the same variants at once. Afterwards the stock rows, the holds, the movement log and
//! the outbox must agree exactly.

mod common;

use std::collections::HashMap;

use common::{cart, cluster, events};
use laravel::db::{self, col, values};
use laravel::time::Timestamp;
use laravel_inventory::prelude::*;
use laravel_inventory::{StockAdjusted, StockCommitted, StockReleased, testing};

const SERVERS: usize = 10;
/// Kinds of request, each run on every server, as 7 and 10 share no factor.
const KINDS: usize = 7;
const REQUESTS: usize = KINDS * 20;
/// Keys of the deliveries a server restocks, each retried by 4 requests.
const DELIVERIES: usize = 5;

/// What a request saw, for the checks after the race.
#[derive(Debug, Default)]
struct Done {
    /// Holds refused because the stock ran out.
    sold_out: usize,
    /// The hold whose time it ran out.
    ran_out: Option<i64>,
    /// How many holds its sweep expired.
    swept: u64,
    /// The key of its restock, and the movement it returned.
    keyed: Option<(String, i64)>,
}

impl Done {
    /// The hold, or `None` when the stock ran out: the one refusal a race for stock may give.
    fn held(&mut self, held: laravel::Result<Hold>) -> Option<Hold> {
        match held {
            Err(e) if e.is_not_enough_stock() => {
                self.sold_out += 1;
                None
            }
            held => Some(held.unwrap()),
        }
    }
}

/// Request `i`, of kind `i % KINDS`, on the variants.
async fn request(i: usize, variants: &[Variant]) -> Done {
    let (a, b) = (&variants[i % 3], &variants[(i + 1) % 3]);
    let quantity = i64::try_from(i % 3 + 1).unwrap();
    let mut done = Done::default();
    match i % KINDS {
        // A shopper changes their mind, then empties the cart.
        0 => {
            let cart = cart().await;
            if done
                .held(Inventory::hold(a, quantity).for_(&cart).await)
                .is_some()
                && let Some(hold) = done.held(Inventory::hold(a, quantity + 1).for_(&cart).await)
            {
                assert_eq!(
                    hold.quantity,
                    quantity + 1,
                    "holding again sets the quantity"
                );
            }
            done.held(Inventory::hold(b, 1).for_(&cart).await);
            Inventory::release(&cart).await.unwrap();
        }
        // A checkout: the cart's holds move to its order, which is paid.
        1 => {
            let (cart, order) = (cart().await, cart().await);
            done.held(Inventory::hold(a, quantity).for_(&cart).await);
            done.held(Inventory::hold(b, 1).for_(&cart).await);
            Inventory::transfer(&cart, &order).await.unwrap();
            Inventory::commit(&order).await.unwrap();
        }
        // A checkout into an order that holds the variant already, sold hold by hold.
        2 => {
            let (cart, order) = (cart().await, cart().await);
            done.held(Inventory::hold(a, 1).for_(&order).await);
            done.held(Inventory::hold(a, quantity).for_(&cart).await);
            for hold in Inventory::transfer(&cart, &order).await.unwrap() {
                hold.commit().await.unwrap();
            }
            Inventory::commit(&order).await.unwrap();
        }
        // An abandoned cart: its time runs out, a sweep gives the stock back, and paying fails.
        3 => {
            let cart = cart().await;
            if let Some(hold) = done.held(Inventory::hold(a, quantity).for_(&cart).await) {
                db::table("inventory_holds")
                    .filter(col("id").eq(hold.id))
                    .update(values! { expires_at: Timestamp::now() - 24.hours() })
                    .await
                    .unwrap();
                done.ran_out = Some(hold.id);
            }
            done.swept = Inventory::sweep().await.unwrap();
            match Inventory::commit(&cart).await {
                Err(e) => assert!(e.is_hold_expired(), "{e}"),
                Ok(sold) => assert!(sold.is_empty(), "an expired hold sold: {sold:?}"),
            }
        }
        // The scheduler's sweep, which runs on every server.
        4 => done.swept = Inventory::sweep().await.unwrap(),
        // A delivery, restocked again by a retry with its key.
        5 => {
            let delivery = i / KINDS % DELIVERIES;
            let key = format!("delivery-{delivery}");
            let movement = Inventory::restock(&variants[delivery % 3], 2)
                .key(&key)
                .await
                .unwrap();
            done.keyed = Some((key, movement.id));
        }
        // One written off as damaged, unless the holds need it, and one a customer returned.
        _ => match Inventory::damage(a, 1).await {
            Err(e) if e.is_below_held() => {}
            damaged => {
                damaged.unwrap();
                Inventory::returned(b, 1).await.unwrap();
            }
        },
    }
    done
}

/// Check each variant's stock is its log, replayed, never oversold, and holds keep what's held.
async fn check_stock(variants: &[Variant]) {
    for variant in variants {
        let mut log = variant.movements().get().await.unwrap();
        log.reverse();
        let (mut on_hand, mut held) = (0, 0);
        for movement in &log {
            on_hand += movement.on_hand_change;
            held += movement.held_change;
            assert_eq!(
                (movement.on_hand_after, movement.held_after),
                (on_hand, held),
                "movement {} of variant {} has the totals after it",
                movement.id,
                variant.id
            );
            assert!(
                held >= 0 && on_hand >= held,
                "movement {} oversold variant {}: {on_hand} on hand, {held} held",
                movement.id,
                variant.id
            );
        }
        let kept: i64 = Hold::query()
            .filter(
                Hold::variant_id.eq(variant.id)
                    & Hold::status.eq(HoldStatus::Active)
                    & Hold::counted.eq(true),
            )
            .pluck(Hold::quantity)
            .await
            .unwrap()
            .iter()
            .sum();
        assert_eq!(
            held, kept,
            "variant {}'s log holds what its holds keep",
            variant.id
        );
        testing::assert_held(variant, kept).await;
        testing::assert_available(variant, on_hand - kept).await;
    }
}

/// Check each hold that ended has the one movement and event of its end, and an active one none.
async fn check_holds() {
    let movements = Movement::query().get().await.unwrap();
    let released: Vec<StockReleased> = events("StockReleased").await;
    let committed: Vec<StockCommitted> = events("StockCommitted").await;
    for hold in Hold::query().get().await.unwrap() {
        let moved = |reason| {
            movements
                .iter()
                .filter(|m| m.hold_id == Some(hold.id) && m.reason == reason)
                .count()
        };
        let gave_back = |reason| {
            released
                .iter()
                .filter(|e| e.hold_id == hold.id && e.reason == reason)
                .count()
        };
        let sold = committed.iter().filter(|e| e.hold_id == hold.id).count();
        let found = [
            moved(MovementReason::Release),
            gave_back(MovementReason::Release),
            moved(MovementReason::Expire),
            gave_back(MovementReason::Expire),
            moved(MovementReason::Commit),
            sold,
        ];
        let expected = match hold.status {
            HoldStatus::Released if found[0] == 0 => [0; 6], // merged into its order's hold
            HoldStatus::Released => [1, 1, 0, 0, 0, 0],
            HoldStatus::Expired => [0, 0, 1, 1, 0, 0],
            HoldStatus::Committed => [0, 0, 0, 0, 1, 1],
            _ => [0; 6],
        };
        assert_eq!(found, expected, "hold {} is {:?}", hold.id, hold.status);
    }
}

#[tokio::test]
async fn ten_servers_selling_the_same_variants_keep_stock_exact() {
    let cluster = cluster(SERVERS).await;
    let variants = cluster
        .on(0, async || {
            let mut variants = Vec::new();
            for _ in 0..3 {
                variants.push(testing::variant(20).await);
            }
            variants
        })
        .await;

    let done = cluster
        .race(REQUESTS, |i| {
            let variants = variants.clone();
            Box::pin(async move { request(i, &variants).await })
        })
        .await;

    cluster
        .on(1, async || {
            let swept = Inventory::sweep().await.unwrap()
                + done.iter().map(|d| d.swept).sum::<u64>();
            assert_eq!(Inventory::sweep().await.unwrap(), 0);

            check_stock(&variants).await;
            check_holds().await;

            let mut ran_out: Vec<i64> = done.iter().filter_map(|d| d.ran_out).collect();
            let mut expired = Hold::query()
                .filter(Hold::status.eq(HoldStatus::Expired))
                .pluck(Hold::id)
                .await
                .unwrap();
            ran_out.sort_unstable();
            expired.sort_unstable();
            assert!(!expired.is_empty(), "some holds ran out");
            assert_eq!(expired, ran_out, "the holds that ran out expired");
            assert_eq!(swept, expired.len() as u64, "each expired once");

            let mut keyed: HashMap<&str, Vec<i64>> = HashMap::new();
            for (key, movement) in done.iter().filter_map(|d| d.keyed.as_ref()) {
                keyed.entry(key).or_default().push(*movement);
            }
            assert_eq!(keyed.len(), DELIVERIES);
            for (key, returned) in keyed {
                let once = Movement::query()
                    .filter(Movement::idempotency_key.eq(key))
                    .get()
                    .await
                    .unwrap();
                assert_eq!(once.len(), 1, "{key} restocked once");
                assert_eq!(once[0].on_hand_change, 2);
                assert!(returned.iter().all(|&id| id == once[0].id), "{key}: {returned:?}");
            }

            let adjustments = Movement::query()
                .filter(Movement::reason.is_in([
                    MovementReason::Restock,
                    MovementReason::Correct,
                    MovementReason::Damage,
                    MovementReason::Return,
                ]))
                .count()
                .await
                .unwrap();
            let adjusted: Vec<StockAdjusted> = events("StockAdjusted").await;
            assert_eq!(adjusted.len() as u64, adjustments);

            let sold = Hold::query()
                .filter(Hold::status.eq(HoldStatus::Committed))
                .count()
                .await
                .unwrap();
            assert!(sold > 0, "some holds sold");
            println!(
                "{REQUESTS} requests on {SERVERS} servers: {} holds sold out, {sold} sold, {} expired",
                done.iter().map(|d| d.sold_out).sum::<usize>(),
                expired.len()
            );
        })
        .await;
}
