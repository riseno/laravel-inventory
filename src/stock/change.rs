//! The one way `on_hand` and `held` change: a conditional update of the stock row, then a
//! movement with the totals after it, in the caller's transaction. The update's condition is the
//! table's CHECK, so a change the stock can't take changes nothing and the database never has to
//! refuse it.

use laravel::db::{self, col, values};

use crate::events::outbox;
use crate::models::owner::Owner;
use crate::stock::{clock, latest};
use crate::{LowStock, Movement, MovementReason, StockLevel};

const LEVELS: &str = "inventory_stock_levels";

/// A change to one stock row: what `on_hand` and `held` move by, and what the movement records.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) reason: MovementReason,
    pub(crate) on_hand: i64,
    pub(crate) held: i64,
    pub(crate) hold_id: Option<i64>,
    pub(crate) reference: Option<Owner>,
    pub(crate) note: Option<String>,
    /// Makes it once only on its stock row: a second change with the key returns the first's
    /// movement.
    pub(crate) key: Option<String>,
}

impl Change {
    pub(crate) const fn new(reason: MovementReason, on_hand: i64, held: i64) -> Self {
        Self {
            reason,
            on_hand,
            held,
            hold_id: None,
            reference: None,
            note: None,
            key: None,
        }
    }
}

/// What [`apply`] did.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// The stock moved, as the movement records.
    Moved(Movement),
    /// A change with the key moved it already, as its movement records: nothing changed now.
    Repeated(Movement),
    /// The stock can't take it, as the row says: nothing changed.
    Refused(StockLevel),
}

/// Apply `change` to the stock row `level`, in the caller's transaction: the row stays locked
/// until it ends. Records [`LowStock`] when the change takes a tracked row's available from above
/// its `low_stock_at` to it or below.
pub(crate) async fn apply(level: i64, change: Change) -> laravel::Result<Outcome> {
    if let Some(key) = &change.key {
        lock(&[level]).await?;
        let repeated = latest(Movement::query().filter(
            Movement::stock_level_id.eq(level) & Movement::idempotency_key.eq(key.as_str()),
        ))?
        .first()
        .await?;
        if let Some(movement) = repeated {
            return Ok(Outcome::Repeated(movement));
        }
    }

    let (on_hand, held) = (change.on_hand, change.held);
    let moved = db::table(LEVELS)
        .filter(col("id").eq(level))
        .filter(db::raw!(
            "held + {held} >= 0 AND (allow_backorder OR on_hand + {on_hand} >= held + {held})"
        ))
        .update(values! {
            on_hand: col("on_hand") + on_hand,
            held: col("held") + held,
            updated_at: clock::now()?,
        })
        .await?;
    let row = latest(StockLevel::query().filter(StockLevel::id.eq(level)))?
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("stock row {level} doesn't exist")))?;
    if moved == 0 {
        return Ok(Outcome::Refused(row));
    }

    let (kind, id) = change
        .reference
        .map_or((None, None), |owner| (Some(owner.kind), Some(owner.id)));
    let movement = Movement::create()
        .stock_level_id(level)
        .variant_id(row.variant_id)
        .reason(change.reason)
        .on_hand_change(on_hand)
        .held_change(held)
        .on_hand_after(row.on_hand)
        .held_after(row.held)
        .hold_id(change.hold_id)
        .reference_type(kind)
        .reference_id(id)
        .note(change.note)
        .idempotency_key(change.key)
        .await?;

    if let (true, Some(threshold)) = (row.tracked, row.low_stock_at) {
        let after = row.on_hand - row.held;
        let before = after - on_hand + held;
        if before > threshold && after <= threshold {
            outbox::record(&LowStock {
                id: outbox::id(),
                variant_id: row.variant_id,
                available: after,
                threshold,
            })
            .await?;
        }
    }
    Ok(Outcome::Moved(movement))
}

/// Lock the stock rows `levels` until the transaction ends, in id order, so transactions that
/// change several never wait on each other's rows. Each is taken by a write, as every change
/// takes it.
pub(crate) async fn lock(levels: &[i64]) -> laravel::Result<()> {
    let mut levels = levels.to_vec();
    levels.sort_unstable();
    levels.dedup();
    for level in levels {
        db::table(LEVELS)
            .filter(col("id").eq(level))
            .update(values! { held: col("held") })
            .await?;
    }
    Ok(())
}

/// The id of `variant`'s stock row, made with the table's defaults if it has none. Safe on every
/// server at once: the row is unique per variant and location.
pub(crate) async fn prepare(variant: i64) -> laravel::Result<i64> {
    db::table(LEVELS)
        .insert_or_ignore(values! {
            variant_id: variant,
            location_id: 0,
            created_at: clock::now()?,
            updated_at: clock::now()?,
        })
        .await?;
    let row = StockLevel::query()
        .filter(StockLevel::variant_id.eq(variant) & StockLevel::location_id.eq(0));
    latest(row)?
        .first()
        .await?
        .map(|level| level.id)
        .ok_or_else(|| laravel::Error::msg(format!("variant {variant} has no stock row")))
}

#[cfg(test)]
mod tests {
    use laravel::db;

    use super::*;
    use crate::common::{cart, cluster, variant};

    async fn stocked(on_hand: i64) -> i64 {
        let level = prepare(variant().await.id).await.unwrap();
        apply(level, Change::new(MovementReason::Restock, on_hand, 0))
            .await
            .unwrap();
        level
    }

    async fn row(level: i64) -> StockLevel {
        StockLevel::find(level).await.unwrap().unwrap()
    }

    async fn low_stock_events() -> u64 {
        db::table("inventory_outbox")
            .filter(col("name").eq("LowStock"))
            .count()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_change_moves_the_stock_and_logs_the_totals_after_it() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let level = stocked(10).await;
                let cart = cart().await;
                let mut hold = Change::new(MovementReason::Hold, 0, 3);
                hold.hold_id = Some(7);
                hold.reference = Some(Owner::of(&cart));
                hold.note = Some("checkout".into());
                let Outcome::Moved(movement) = apply(level, hold).await.unwrap() else {
                    panic!("10 on hand takes a hold of 3");
                };
                assert_eq!((movement.on_hand_after, movement.held_after), (10, 3));
                assert_eq!((movement.on_hand_change, movement.held_change), (0, 3));
                assert_eq!(movement.reference_type.as_deref(), Some("carts"));
                assert_eq!(movement.reference_id, Some(cart.id.cast_signed()));
                assert_eq!(
                    (movement.hold_id, movement.note.as_deref()),
                    (Some(7), Some("checkout"))
                );

                let stock = crate::Stock::of(&row(level).await);
                assert_eq!((stock.on_hand, stock.held, stock.available), (10, 3, 7));
                let reasons: Vec<_> = Movement::query()
                    .filter(Movement::stock_level_id.eq(level))
                    .latest(Movement::id)
                    .get()
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|movement| movement.reason)
                    .collect();
                assert_eq!(reasons, [MovementReason::Hold, MovementReason::Restock]);
            })
            .await;
    }

    #[tokio::test]
    async fn a_change_the_stock_cant_take_changes_nothing() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let level = stocked(10).await;
                for (on_hand, held) in [(0, 11), (0, -1), (-11, 0)] {
                    let outcome = apply(level, Change::new(MovementReason::Hold, on_hand, held))
                        .await
                        .unwrap();
                    let Outcome::Refused(row) = outcome else {
                        panic!("10 on hand refuses {on_hand} on hand and {held} held");
                    };
                    assert_eq!((row.on_hand, row.held), (10, 0));
                }
                assert_eq!(Movement::query().count().await.unwrap(), 1);

                row(level)
                    .await
                    .update()
                    .allow_backorder(true)
                    .await
                    .unwrap();
                let backordered = apply(level, Change::new(MovementReason::Hold, 0, 15))
                    .await
                    .unwrap();
                assert!(matches!(backordered, Outcome::Moved(m) if m.held_after == 15));
                let below = apply(level, Change::new(MovementReason::Release, 0, -16))
                    .await
                    .unwrap();
                assert!(
                    matches!(below, Outcome::Refused(_)),
                    "held never goes below 0"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn a_key_makes_a_change_once() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let level = prepare(variant().await.id).await.unwrap();
                let restock = || {
                    let mut change = Change::new(MovementReason::Restock, 5, 0);
                    change.key = Some("PO-1042".into());
                    change
                };
                let Outcome::Moved(first) = apply(level, restock()).await.unwrap() else {
                    panic!("the first restock moves the stock");
                };
                let Outcome::Repeated(again) = apply(level, restock()).await.unwrap() else {
                    panic!("the second returns the first's movement");
                };
                assert_eq!(again.id, first.id);
                assert_eq!(row(level).await.on_hand, 5);
                assert_eq!(Movement::query().count().await.unwrap(), 1);
            })
            .await;
    }

    #[tokio::test]
    async fn low_stock_is_recorded_once_each_time_it_crosses() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let level = prepare(variant().await.id).await.unwrap();
                row(level)
                    .await
                    .update()
                    .low_stock_at(Some(3))
                    .await
                    .unwrap();
                let change = async |held| {
                    apply(level, Change::new(MovementReason::Hold, 0, held))
                        .await
                        .unwrap();
                    low_stock_events().await
                };
                apply(level, Change::new(MovementReason::Restock, 10, 0))
                    .await
                    .unwrap();
                assert_eq!(low_stock_events().await, 0, "a restock from 0 rises");
                assert_eq!(change(6).await, 0, "4 available is above 3");
                assert_eq!(change(1).await, 1, "3 available is low");
                assert_eq!(change(1).await, 1, "still low: no second event");
                assert_eq!(change(-3).await, 1, "back above");
                assert_eq!(change(2).await, 2, "low again");

                let untracked = prepare(variant().await.id).await.unwrap();
                let mut row = row(untracked).await;
                row.update()
                    .tracked(false)
                    .low_stock_at(Some(3))
                    .await
                    .unwrap();
                apply(untracked, Change::new(MovementReason::Restock, 5, 0))
                    .await
                    .unwrap();
                apply(untracked, Change::new(MovementReason::Damage, -5, 0))
                    .await
                    .unwrap();
                assert_eq!(
                    low_stock_events().await,
                    2,
                    "a variant that isn't tracked isn't low"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn a_variant_has_one_stock_row() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let variant = variant().await.id;
                assert_eq!(
                    prepare(variant).await.unwrap(),
                    prepare(variant).await.unwrap()
                );
                assert_eq!(StockLevel::query().count().await.unwrap(), 1);
                lock(&[prepare(variant).await.unwrap(); 2]).await.unwrap();
            })
            .await;
    }

    #[tokio::test]
    async fn servers_racing_for_the_last_ones_never_oversell() {
        let cluster = cluster(3).await;
        let level = cluster.on(0, async || stocked(5).await).await;
        let outcomes = cluster
            .race(12, |_| {
                Box::pin(async move {
                    db::transaction(async |_| {
                        apply(level, Change::new(MovementReason::Hold, 0, 1)).await
                    })
                    .await
                    .unwrap()
                })
            })
            .await;
        let moved = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Outcome::Moved(_)))
            .count();
        assert_eq!(moved, 5);
        cluster
            .on(1, async || {
                let row = row(level).await;
                assert_eq!((row.on_hand, row.held), (5, 5));
                let holds = Movement::query()
                    .filter(Movement::reason.eq(MovementReason::Hold))
                    .count()
                    .await
                    .unwrap();
                assert_eq!(holds, 5);
            })
            .await;
    }
}
