//! Restocks, corrections, damage and returns, the settings of a stock row, and low stock, on a
//! migrated database, from many servers at once.

mod common;

use common::{cart, cluster, error, events, variant};
use laravel::db;
use laravel_inventory::prelude::*;
use laravel_inventory::{LowStock, StockAdjusted};

/// The `StockAdjusted` events in the outbox.
async fn adjusted() -> Vec<StockAdjusted> {
    events("StockAdjusted").await
}

#[tokio::test]
async fn each_adjustment_logs_a_movement_and_records_stock_adjusted() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let cart = cart().await;
            let restocked = Inventory::restock(&variant, 10)
                .because("PO-1042")
                .reference(&cart)
                .await
                .unwrap();
            assert_eq!(restocked.reason, MovementReason::Restock);
            assert_eq!(
                (restocked.on_hand_change, restocked.on_hand_after),
                (10, 10)
            );
            assert_eq!(restocked.note.as_deref(), Some("PO-1042"));
            assert_eq!(restocked.reference_type.as_deref(), Some("carts"));
            assert_eq!(restocked.reference_id, Some(cart.id.cast_signed()));

            let damaged = Inventory::damage(&variant, 2).await.unwrap();
            let returned = Inventory::returned(&variant, 1).await.unwrap();
            let corrected = Inventory::correct(&variant, 37).await.unwrap();
            let moves: Vec<_> = [&restocked, &damaged, &returned, &corrected]
                .iter()
                .map(|m| (m.reason, m.on_hand_change, m.on_hand_after, m.held_after))
                .collect();
            assert_eq!(
                moves,
                [
                    (MovementReason::Restock, 10, 10, 0),
                    (MovementReason::Damage, -2, 8, 0),
                    (MovementReason::Return, 1, 9, 0),
                    (MovementReason::Correct, 28, 37, 0),
                ]
            );
            assert_eq!(variant.stock().await.unwrap().on_hand, 37);
            assert_eq!(variant.movements().count().await.unwrap(), 4);

            let mut events: Vec<_> = adjusted()
                .await
                .into_iter()
                .map(|e| (e.movement_id, e.variant_id, e.reason, e.change, e.on_hand))
                .collect();
            events.sort_unstable_by_key(|e| e.0);
            assert_eq!(
                events,
                [&restocked, &damaged, &returned, &corrected].map(|m| (
                    m.id,
                    variant.id,
                    m.reason,
                    m.on_hand_change,
                    m.on_hand_after
                ))
            );
        })
        .await;
}

#[tokio::test]
async fn a_quantity_or_a_key_out_of_range_is_invalid() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let key = "A key must have 1 to 128 characters.";
            for (adjustment, reason) in [
                (
                    Inventory::restock(&variant, 0),
                    "A quantity must be 1 or more.",
                ),
                (
                    Inventory::damage(&variant, -1),
                    "A quantity must be 1 or more.",
                ),
                (
                    Inventory::returned(&variant, 0),
                    "A quantity must be 1 or more.",
                ),
                (
                    Inventory::correct(&variant, -1),
                    "A count can't be below 0.",
                ),
                (
                    Inventory::restock(&variant, 1_000_000_001),
                    "A quantity can't be over 1,000,000,000.",
                ),
                (
                    Inventory::restock(&variant, i64::MAX),
                    "A quantity can't be over 1,000,000,000.",
                ),
                (
                    Inventory::correct(&variant, 1_000_000_001),
                    "A count can't be over 1,000,000,000.",
                ),
                (Inventory::restock(&variant, 1).key(""), key),
                (Inventory::restock(&variant, 1).key("  "), key),
                (Inventory::restock(&variant, 1).key("k".repeat(129)), key),
            ] {
                let invalid = error(&adjustment.await.unwrap_err());
                assert!(matches!(invalid, Error::Invalid { .. }), "{invalid}");
                assert_eq!(
                    invalid.message(),
                    reason,
                    "a JSON client is told why: {invalid}"
                );
            }
            let threshold = Inventory::settings(&variant)
                .low_stock_at(1_000_000_001)
                .await;
            assert!(threshold.unwrap_err().is_invalid());
            assert_eq!(variant.movements().count().await.unwrap(), 0);
            assert!(adjusted().await.is_empty());

            let most = Inventory::restock(&variant, 1_000_000_000)
                .key("k".repeat(128))
                .await
                .unwrap();
            assert_eq!(most.on_hand_after, 1_000_000_000);
        })
        .await;
}

#[tokio::test]
async fn a_key_adjusts_once_with_one_event() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let first = Inventory::restock(&variant, 5).key("PO-7").await.unwrap();
            let again = Inventory::restock(&variant, 5).key("PO-7").await.unwrap();
            assert_eq!(again.id, first.id);
            assert_eq!(variant.stock().await.unwrap().on_hand, 5);
            assert_eq!(adjusted().await.len(), 1);

            let reused = Error::KeyReused { key: "PO-7".into() };
            for other in [
                Inventory::restock(&variant, 7).key("PO-7"),
                Inventory::returned(&variant, 5).key("PO-7"),
                Inventory::correct(&variant, 5).key("PO-7"),
            ] {
                assert_eq!(error(&other.await.unwrap_err()), reused);
            }

            // A count with the same key is the same count, even once the stock has moved.
            let counted = Inventory::correct(&variant, 9)
                .key("count-1")
                .await
                .unwrap();
            Inventory::damage(&variant, 1).await.unwrap();
            let recount = Inventory::correct(&variant, 9)
                .key("count-1")
                .await
                .unwrap();
            assert_eq!(recount.id, counted.id);
            assert_eq!(variant.stock().await.unwrap().on_hand, 8);
            assert_eq!(adjusted().await.len(), 3);
        })
        .await;
}

#[tokio::test]
async fn a_correct_to_the_same_count_logs_zero() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            Inventory::restock(&variant, 4).await.unwrap();
            let counted = Inventory::correct(&variant, 4)
                .because("stocktake")
                .await
                .unwrap();
            assert_eq!((counted.on_hand_change, counted.on_hand_after), (0, 4));
            assert_eq!(variant.movements().count().await.unwrap(), 2);
            assert_eq!(adjusted().await.len(), 2);
        })
        .await;
}

#[tokio::test]
async fn an_untracked_variant_still_counts_its_adjustments() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            Inventory::settings(&variant).tracked(false).await.unwrap();
            Inventory::restock(&variant, 3).await.unwrap();
            Inventory::damage(&variant, 1).await.unwrap();
            let stock = variant.stock().await.unwrap();
            assert!(!stock.tracked);
            assert_eq!(stock.on_hand, 2);
            assert_eq!(variant.movements().count().await.unwrap(), 2);
        })
        .await;
}

#[tokio::test]
async fn settings_change_only_what_is_set_and_move_no_stock() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let untouched = Inventory::settings(&variant).await.unwrap();
            assert!(untouched.tracked && !untouched.allow_backorder);
            assert_eq!(untouched.low_stock_at, None);

            let stock = Inventory::settings(&variant)
                .tracked(false)
                .allow_backorder(true)
                .low_stock_at(5)
                .await
                .unwrap();
            assert!(!stock.tracked && stock.allow_backorder);
            assert_eq!(stock.low_stock_at, Some(5));

            let stock = Inventory::settings(&variant)
                .low_stock_at(None)
                .await
                .unwrap();
            assert!(
                !stock.tracked && stock.allow_backorder,
                "only what's set changes"
            );
            assert_eq!(stock.low_stock_at, None);

            let invalid = Inventory::settings(&variant)
                .low_stock_at(-1)
                .await
                .unwrap_err();
            assert!(invalid.is_invalid(), "{invalid}");

            assert_eq!(variant.movements().count().await.unwrap(), 0);
            assert_eq!(db::table("inventory_outbox").count().await.unwrap(), 0);
        })
        .await;
}

#[tokio::test]
async fn damage_that_crosses_the_threshold_records_low_stock() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            Inventory::settings(&variant).low_stock_at(5).await.unwrap();
            Inventory::restock(&variant, 10).await.unwrap();
            Inventory::damage(&variant, 4).await.unwrap();
            assert!(
                events::<LowStock>("LowStock").await.is_empty(),
                "6 isn't low"
            );

            Inventory::damage(&variant, 2).await.unwrap();
            let low = events::<LowStock>("LowStock").await;
            assert_eq!(low.len(), 1);
            assert_eq!(low[0].variant_id, variant.id);
        })
        .await;
}

#[tokio::test]
async fn servers_restocking_at_once_add_up() {
    let cluster = cluster(3).await;
    let variant = cluster.on(0, variant).await;

    let restocks = cluster
        .race(10, |i| {
            let variant = variant.clone();
            Box::pin(async move { Inventory::restock(&variant, 1).key(format!("PO-{i}")).await })
        })
        .await;
    assert!(restocks.iter().all(Result::is_ok), "{restocks:?}");

    let repeats = cluster
        .race(10, |_| {
            let variant = variant.clone();
            Box::pin(async move { Inventory::restock(&variant, 1).key("PO-once").await })
        })
        .await;
    let first = repeats[0].as_ref().unwrap().id;
    assert!(
        repeats.iter().all(|m| m.as_ref().unwrap().id == first),
        "{repeats:?}"
    );

    cluster
        .on(1, async || {
            assert_eq!(variant.stock().await.unwrap().on_hand, 11);
            assert_eq!(variant.movements().count().await.unwrap(), 11);
            let events = adjusted().await;
            assert_eq!(events.len(), 11);
            assert!(events.iter().all(|e| e.variant_id == variant.id));
        })
        .await;
}
