//! Holds: setting, releasing, committing, transferring and expiring them, on one server and on
//! several at once.

mod common;

use common::{cart, cluster, error, variant};
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_inventory::prelude::*;
use laravel_inventory::testing;

/// An active variant with `on_hand` in stock and no movements.
async fn on_sale(on_hand: i64) -> Variant {
    let mut variant = variant().await;
    variant
        .update()
        .status(ProductStatus::Active)
        .await
        .unwrap();
    let mut product = variant.product().first().await.unwrap().unwrap();
    product
        .update()
        .status(ProductStatus::Active)
        .await
        .unwrap();
    db::table("inventory_stock_levels")
        .insert(values! {
            variant_id: variant.id,
            on_hand: on_hand,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    variant
}

async fn track(variant: &Variant, tracked: bool) {
    db::table("inventory_stock_levels")
        .filter(col("variant_id").eq(variant.id))
        .update(values! { tracked: tracked })
        .await
        .unwrap();
}

/// What `variant.stock()` reads: on hand and held.
async fn stock(variant: &Variant) -> (i64, i64) {
    let stock = variant.stock().await.unwrap();
    (stock.on_hand, stock.held)
}

/// Each movement's reason and changes to on hand and held, oldest first.
async fn moved(variant: &Variant) -> Vec<(MovementReason, i64, i64)> {
    let mut moved: Vec<_> = variant
        .movements()
        .get()
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.reason, m.on_hand_change, m.held_change))
        .collect();
    moved.reverse();
    moved
}

async fn events(name: &str) -> u64 {
    db::table("inventory_outbox")
        .filter(col("name").eq(name))
        .count()
        .await
        .unwrap()
}

/// Run the holds' time out: the tests can't wait for the clock.
#[tokio::test]
async fn a_hold_sets_what_the_owner_keeps() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(10).await;
            let cart = cart().await;
            let first = cart.hold(&variant, 2).await.unwrap();
            assert_eq!((first.quantity, first.status), (2, HoldStatus::Active));
            assert!(first.counted);
            let again = cart
                .hold(&variant, 3)
                .expires_in(30.minutes())
                .await
                .unwrap();
            assert_eq!((again.id, again.quantity), (first.id, 3));
            assert!(again.expires_at > first.expires_at, "the time starts again");
            assert_eq!(stock(&variant).await, (10, 3));
            assert_eq!(
                moved(&variant).await,
                [(MovementReason::Hold, 0, 2), (MovementReason::Hold, 0, 1)]
            );
            assert_eq!(cart.holds().count().await.unwrap(), 1);
            assert_eq!(events("StockHeld").await, 2);

            // Once its time is up, holding again expires it and starts a new one.
            testing::expire(&first).await;
            let new = cart.hold(&variant, 1).await.unwrap();
            assert_ne!(new.id, first.id);
            assert_eq!(stock(&variant).await, (10, 1));
            let old = Hold::find(first.id).await.unwrap().unwrap();
            assert_eq!(old.status, HoldStatus::Expired);
            assert_eq!(old.active_key, None);
        })
        .await;
}

#[tokio::test]
async fn a_hold_the_stock_cant_take_changes_nothing() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(5).await;
            let (mine, theirs) = (cart().await, cart().await);
            mine.hold(&variant, 3).await.unwrap();
            theirs.hold(&variant, 2).await.unwrap();

            let refused = mine.hold(&variant, 4).await.unwrap_err();
            assert!(refused.is_not_enough_stock());
            assert_eq!(
                error(&refused),
                Error::NotEnoughStock {
                    variant_id: variant.id,
                    available: 3,
                    requested: 4,
                },
                "the owner's own 3 count as available to it"
            );
            assert_eq!(stock(&variant).await, (5, 5));
            assert_eq!(mine.holds().first().await.unwrap().unwrap().quantity, 3);
            assert_eq!(moved(&variant).await.len(), 2);
        })
        .await;
}

#[tokio::test]
async fn only_a_variant_on_sale_is_held() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let cart = cart().await;
            let draft = variant().await;
            let refused = cart.hold(&draft, 1).await.unwrap_err();
            assert_eq!(
                error(&refused),
                Error::NotForSale {
                    variant_id: draft.id
                }
            );
            assert_eq!(StockLevel::query().count().await.unwrap(), 0);

            let variant = on_sale(5).await;
            Inventory::settings(&variant)
                .allow_backorder(true)
                .await
                .unwrap();
            for (hold, reason) in [
                (cart.hold(&variant, 0), "A quantity must be 1 or more."),
                (
                    cart.hold(&variant, 1_000_000_001),
                    "A quantity can't be over 1,000,000,000.",
                ),
                (
                    cart.hold(&variant, 1)
                        .expires_in(std::time::Duration::from_millis(500)),
                    "A hold must last at least a second.",
                ),
                (
                    cart.hold(&variant, 1)
                        .expires_in(std::time::Duration::from_secs(31 * 24 * 60 * 60)),
                    "A hold can last at most 30 days.",
                ),
            ] {
                let invalid = error(&hold.await.unwrap_err());
                assert!(matches!(invalid, Error::Invalid { .. }), "{invalid}");
                assert_eq!(
                    invalid.message(),
                    reason,
                    "a JSON client is told why: {invalid}"
                );
            }
            assert_eq!(Hold::query().count().await.unwrap(), 0);
        })
        .await;
}

#[tokio::test]
async fn an_owner_reads_and_releases_the_hold_of_one_variant() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let (shirt, mug) = (on_sale(10).await, on_sale(10).await);
            let cart = cart().await;
            assert!(cart.hold_of(&shirt).await.unwrap().is_none());
            let held = cart.hold(&shirt, 2).await.unwrap();
            cart.hold(&mug, 1).await.unwrap();
            let read = cart.hold_of(&shirt).await.unwrap().map(|hold| hold.id);
            assert_eq!(read, Some(held.id));

            let released = cart.release().only(&shirt).await.unwrap();
            assert_eq!(released.iter().map(|h| h.id).collect::<Vec<_>>(), [held.id]);
            assert!(cart.hold_of(&shirt).await.unwrap().is_none());
            assert!(cart.release().only(&shirt).await.unwrap().is_empty());
            assert_eq!((stock(&shirt).await, stock(&mug).await), ((10, 0), (10, 1)));
        })
        .await;
}

#[tokio::test]
async fn a_variant_that_isnt_tracked_never_runs_out() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(0).await;
            track(&variant, false).await;
            let cart = cart().await;
            let hold = cart.hold(&variant, 3).await.unwrap();
            assert!(!hold.counted);
            cart.hold(&variant, 5).await.unwrap();
            assert_eq!(stock(&variant).await, (0, 0));

            let released = cart.release().await.unwrap();
            assert_eq!(released[0].status, HoldStatus::Released);
            assert_eq!(moved(&variant).await, []);
            assert_eq!(events("StockReleased").await, 1);
        })
        .await;
}

#[tokio::test]
async fn a_hold_made_untracked_counts_once_tracked() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(1).await;
            track(&variant, false).await;
            let (mine, theirs) = (cart().await, cart().await);
            mine.hold(&variant, 1).await.unwrap();
            track(&variant, true).await;

            let refused = mine.hold(&variant, 100).await.unwrap_err();
            assert_eq!(
                error(&refused),
                Error::NotEnoughStock {
                    variant_id: variant.id,
                    available: 1,
                    requested: 100,
                }
            );
            let hold = mine.hold(&variant, 1).await.unwrap();
            assert!(hold.counted);
            assert_eq!(stock(&variant).await, (1, 1));
            let other = theirs.hold(&variant, 1).await;
            assert!(other.unwrap_err().is_not_enough_stock());

            track(&variant, false).await;
            let hold = mine.hold(&variant, 5).await.unwrap();
            assert!(!hold.counted);
            assert_eq!(
                stock(&variant).await,
                (1, 0),
                "it gave back what it counted"
            );
            assert_eq!(
                moved(&variant).await,
                [(MovementReason::Hold, 0, 1), (MovementReason::Hold, 0, -1)]
            );
            mine.release().await.unwrap();
            assert_eq!(stock(&variant).await, (1, 0));
        })
        .await;
}

#[tokio::test]
async fn a_hold_is_released_or_committed_once() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(10).await;
            let (cart, order) = (cart().await, cart().await);
            let hold = cart.hold(&variant, 2).await.unwrap();
            let released = hold.release().await.unwrap();
            assert_eq!(released.status, HoldStatus::Released);
            assert_eq!(released.active_key, None);
            assert_eq!(stock(&variant).await, (10, 0));
            assert_eq!(
                error(&hold.release().await.unwrap_err()),
                Error::HoldNotActive {
                    hold_id: hold.id,
                    status: HoldStatus::Released,
                }
            );

            order.hold(&variant, 3).await.unwrap();
            let sold = order.commit().await.unwrap();
            assert_eq!((sold.len(), sold[0].status), (1, HoldStatus::Committed));
            assert_eq!(stock(&variant).await, (7, 0));
            assert!(sold[0].commit().await.unwrap_err().is_hold_not_active());
            assert!(order.commit().await.unwrap().is_empty());
            assert_eq!(
                moved(&variant).await,
                [
                    (MovementReason::Hold, 0, 2),
                    (MovementReason::Release, 0, -2),
                    (MovementReason::Hold, 0, 3),
                    (MovementReason::Commit, -3, -3),
                ]
            );
            assert_eq!(
                (
                    events("StockReleased").await,
                    events("StockCommitted").await
                ),
                (1, 1)
            );
        })
        .await;
}

#[tokio::test]
async fn a_hold_whose_time_is_up_refuses_to_commit_and_expires_once() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let (shirt, mug) = (on_sale(10).await, on_sale(10).await);
            let cart = cart().await;
            let late = cart.hold(&shirt, 2).await.unwrap();
            cart.hold(&mug, 1).await.unwrap();
            testing::expire(&late).await;

            assert_eq!(
                error(&late.commit().await.unwrap_err()),
                Error::HoldExpired { hold_id: late.id }
            );
            assert!(cart.commit().await.unwrap_err().is_hold_expired());
            assert_eq!(stock(&mug).await, (10, 1), "commit sells all or none");

            cluster.apps[0]
                .command("inventory:sweep")
                .await
                .assert_successful()
                .assert_error_output_contains("Expired 1 hold.");
            assert_eq!(Inventory::sweep().await.unwrap(), 0);
            assert_eq!(stock(&shirt).await, (10, 0));
            assert_eq!(moved(&shirt).await[1], (MovementReason::Expire, 0, -2));
            assert!(late.commit().await.unwrap_err().is_hold_not_active());
            assert_eq!(cart.commit().await.unwrap().len(), 1);
            assert_eq!(stock(&mug).await, (9, 0));
        })
        .await;
}

#[tokio::test]
async fn a_payment_after_the_sweep_expired_the_holds_is_refused_not_a_replay() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let (shirt, mug) = (on_sale(10).await, on_sale(10).await);
            let (cart, order) = (cart().await, cart().await);
            cart.hold(&shirt, 2).await.unwrap();
            cart.hold(&mug, 1).await.unwrap();
            for hold in cart.transfer_holds_to(&order).await.unwrap() {
                testing::expire(&hold).await;
            }
            assert_eq!(Inventory::sweep().await.unwrap(), 2);

            assert!(order.commit().await.unwrap_err().is_hold_expired());
            assert_eq!((stock(&shirt).await, stock(&mug).await), ((10, 0), (10, 0)));

            // Held again and paid, a replay of the payment sells nothing.
            order.hold(&shirt, 2).await.unwrap();
            assert_eq!(order.commit().await.unwrap().len(), 1);
            assert!(order.commit().await.unwrap().is_empty());
            assert_eq!(stock(&shirt).await, (8, 0));
        })
        .await;
}

#[tokio::test]
async fn a_sweep_skips_a_stock_row_it_cant_expire_and_carries_on() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            // A hold of 5 on a row that holds none, as a write around the package leaves it.
            let broken = on_sale(10).await;
            let level = StockLevel::query()
                .filter(StockLevel::variant_id.eq(broken.id))
                .first()
                .await
                .unwrap()
                .unwrap();
            let stuck = db::table("inventory_holds")
                .insert_get_id(
                    values! {
                        variant_id: broken.id,
                        stock_level_id: level.id,
                        owner_type: "carts",
                        owner_id: i64::try_from(cart().await.id).unwrap(),
                        quantity: 5,
                        status: HoldStatus::Active,
                        expires_at: Timestamp::now() - 24.hours(),
                        created_at: Timestamp::now(),
                        updated_at: Timestamp::now(),
                    },
                    "id",
                )
                .await
                .unwrap();
            let variant = on_sale(10).await;
            let late = cart().await.hold(&variant, 2).await.unwrap();
            testing::expire(&late).await;

            assert_eq!(Inventory::sweep().await.unwrap(), 1);
            assert_eq!(stock(&variant).await, (10, 0));
            let stuck = Hold::find(stuck).await.unwrap().unwrap();
            assert_eq!(
                stuck.status,
                HoldStatus::Active,
                "left for the log's reader"
            );
            assert_eq!(stock(&broken).await, (10, 0));
        })
        .await;
}

#[tokio::test]
async fn a_transfer_moves_the_holds_and_adds_to_the_ones_there() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let (shirt, mug) = (on_sale(10).await, on_sale(10).await);
            let (cart, order) = (cart().await, cart().await);
            let moving = cart.hold(&shirt, 2).await.unwrap();
            let merging = cart.hold(&mug, 1).await.unwrap();
            let there = order.hold(&mug, 3).await.unwrap();
            let before = (moved(&shirt).await.len(), moved(&mug).await.len());

            let holds = cart
                .transfer_holds_to(&order)
                .expires_in(60.minutes())
                .await
                .unwrap();
            let got: Vec<_> = holds.iter().map(|h| (h.id, h.quantity)).collect();
            assert_eq!(got, [(moving.id, 2), (there.id, 4)]);
            assert!(holds.iter().all(|h| h.owner_id == order.id.cast_signed()));
            assert!(holds[0].expires_at > moving.expires_at);
            let merged = Hold::find(merging.id).await.unwrap().unwrap();
            assert_eq!(merged.status, HoldStatus::Released);
            assert_eq!(cart.holds().count().await.unwrap(), 0);
            assert_eq!(order.holds().count().await.unwrap(), 2);
            assert_eq!((stock(&shirt).await, stock(&mug).await), ((10, 2), (10, 4)));
            assert_eq!(
                (moved(&shirt).await.len(), moved(&mug).await.len()),
                before,
                "the stock stayed held"
            );
            assert_eq!(events("StockHeld").await, 5);
            assert_eq!(events("StockReleased").await, 0);

            assert!(cart.transfer_holds_to(&order).await.unwrap().is_empty());
            let late = cart.hold(&shirt, 1).await.unwrap();
            testing::expire(&late).await;
            assert!(
                cart.transfer_holds_to(&order)
                    .await
                    .unwrap_err()
                    .is_hold_expired()
            );
            assert_eq!(
                Hold::find(late.id).await.unwrap().unwrap().owner_id,
                late.owner_id
            );
            assert!(
                order
                    .transfer_holds_to(&order)
                    .await
                    .unwrap_err()
                    .is_invalid()
            );
        })
        .await;
}

#[tokio::test]
async fn a_hold_read_before_a_transfer_is_the_new_owners_to_change() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(10).await;
            let (cart, order) = (cart().await, cart().await);
            let stale = cart.hold(&variant, 2).await.unwrap();
            cart.transfer_holds_to(&order).await.unwrap();

            let moved_away = Error::HoldMoved { hold_id: stale.id };
            assert_eq!(error(&stale.release().await.unwrap_err()), moved_away);
            assert_eq!(error(&stale.commit().await.unwrap_err()), moved_away);
            assert_eq!(stock(&variant).await, (10, 2), "the order keeps it");
            assert_eq!(order.commit().await.unwrap().len(), 1);
            assert_eq!(stock(&variant).await, (8, 0));
        })
        .await;
}

#[tokio::test]
async fn a_merged_hold_gives_back_what_it_keeps() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = on_sale(10).await;
            let (cart, order) = (cart().await, cart().await);
            track(&variant, false).await;
            cart.hold(&variant, 2).await.unwrap();
            track(&variant, true).await;
            order.hold(&variant, 3).await.unwrap();

            cart.transfer_holds_to(&order).await.unwrap();
            assert_eq!(
                stock(&variant).await,
                (10, 5),
                "the order's hold counts all 5"
            );
            laravel_inventory::testing::assert_moved(&variant, MovementReason::Hold, 2).await;
            order.release().await.unwrap();
            assert_eq!(stock(&variant).await, (10, 0));
        })
        .await;
}

#[tokio::test]
async fn servers_racing_for_the_last_ones_never_oversell() {
    let cluster = cluster(3).await;
    let variant = cluster.on(0, async || on_sale(5).await).await;
    let held = cluster
        .race(12, |_| {
            let variant = variant.clone();
            Box::pin(async move {
                let cart = cart().await;
                cart.hold(&variant, 1).await.map_err(|e| error(&e))
            })
        })
        .await;
    assert_eq!(held.iter().filter(|hold| hold.is_ok()).count(), 5);
    assert!(
        held.iter()
            .filter_map(|hold| hold.as_ref().err())
            .all(|e| matches!(e, Error::NotEnoughStock { available: 0, .. }))
    );
    cluster
        .on(1, async || {
            assert_eq!(stock(&variant).await, (5, 5));
            assert_eq!(moved(&variant).await.len(), 5);
            assert_eq!(Hold::query().count().await.unwrap(), 5);
        })
        .await;
}

#[tokio::test]
async fn a_stale_release_racing_a_transfer_never_takes_the_new_owners_hold() {
    let cluster = cluster(2).await;
    for _ in 0..5 {
        let (variant, cart, order, stale) = cluster
            .on(0, async || {
                let variant = on_sale(10).await;
                let (cart, order) = (cart().await, cart().await);
                let stale = cart.hold(&variant, 2).await.unwrap();
                (variant, cart, order, stale)
            })
            .await;
        let got = cluster
            .race(2, |i| {
                let (cart, order, stale) = (cart.clone(), order.clone(), stale.clone());
                Box::pin(async move {
                    let done = if i == 0 {
                        cart.transfer_holds_to(&order)
                            .await
                            .map(|holds| holds.len())
                    } else {
                        stale.release().await.map(|_| 0)
                    };
                    done.map_err(|e| error(&e))
                })
            })
            .await;
        let after = cluster
            .on(1, async || {
                (stock(&variant).await, order.holds().count().await.unwrap())
            })
            .await;
        match got.as_slice() {
            [Ok(1), Err(Error::HoldMoved { .. })] => assert_eq!(after, ((10, 2), 1)),
            [Ok(0), Ok(0)] => assert_eq!(after, ((10, 0), 0)),
            _ => panic!("transfer and release: {got:?}"),
        }
    }
}

#[tokio::test]
async fn servers_sweeping_at_once_expire_each_hold_once() {
    let cluster = cluster(4).await;
    let variants = cluster
        .on(0, async || {
            let mut variants = Vec::new();
            for _ in 0..5 {
                let variant = on_sale(10).await;
                for _ in 0..4 {
                    testing::expire(&cart().await.hold(&variant, 2).await.unwrap()).await;
                }
                variants.push(variant);
            }
            variants
        })
        .await;
    let expired = cluster
        .race(4, |_| Box::pin(async { Inventory::sweep().await.unwrap() }))
        .await;
    assert_eq!(expired.iter().sum::<u64>(), 20);
    cluster
        .on(2, async || {
            let expiries = Movement::query()
                .filter(Movement::reason.eq(MovementReason::Expire))
                .count()
                .await
                .unwrap();
            assert_eq!(expiries, 20);
            assert_eq!(events("StockReleased").await, 20);
            for variant in &variants {
                assert_eq!(stock(variant).await, (10, 0));
            }
        })
        .await;
}
