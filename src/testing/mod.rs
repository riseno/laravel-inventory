//! Helpers for the application's tests: a variant in stock, a hold that has run out, a
//! [`LowStock`] for a listener, and checks of its stock and its log. They read the database, so
//! they hold under `event::fake()`, and they panic with what they found, as assertions do.
//!
//! ```no_run
//! use laravel_inventory::prelude::*;
//! use laravel_inventory::testing;
//!
//! # async fn example(cart: impl HoldsStock) -> laravel::Result<()> {
//! let variant = testing::variant(10).await;
//! cart.hold(&variant, 2).await?;
//! testing::assert_available(&variant, 8).await;
//! testing::assert_moved(&variant, MovementReason::Hold, 2).await;
//! # Ok(()) }
//! ```

use laravel::db::{self, col, values};
use laravel::model::Model;
use laravel_currency::Money;

use crate::events::outbox;
use crate::stock::clock;
use crate::{Hold, HoldStatus, LowStock, Movement, MovementReason, Product, Variant};

/// The variant of a new `Active` product with no options, priced USD 10.00, with `stock` on hand
/// from one `Restock` movement (none for 0).
///
/// ```no_run
/// # async fn example() {
/// let variant = laravel_inventory::testing::variant(10).await;
/// # }
/// ```
///
/// # Panics
///
/// When the product can't be made, such as for a `stock` below 0 or with no database.
pub async fn variant(stock: i64) -> Variant {
    let product = Product::make("Test product")
        .handle(format!(
            "test-{}",
            laravel::str::ulid().to_string().to_lowercase()
        ))
        .price(Money::of("10.00", "USD").expect("USD 10.00 is a price"))
        .stock(stock)
        .active()
        .await
        .unwrap_or_else(|e| panic!("testing::variant({stock}) couldn't make a product: {e}"));
    product
        .variants()
        .first()
        .await
        .unwrap_or_else(|e| panic!("testing::variant({stock}) couldn't read its variant: {e}"))
        .expect("a product with no options has one variant")
}

/// Make `hold` run out now, as if its time had passed: the next
/// [`Inventory::sweep`](crate::Inventory::sweep) or `inventory:sweep` expires it and gives its
/// stock back. Waiting out `expires_in` can't do it in a `#[laravel::test]`, which runs in one
/// transaction: PostgreSQL's clock stands still inside one.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
/// use laravel_inventory::testing;
///
/// # async fn example(cart: impl HoldsStock, variant: Variant) -> laravel::Result<()> {
/// let hold = cart.hold(&variant, 2).await?;
/// testing::expire(&hold).await;
/// assert_eq!(Inventory::sweep().await?, 1);
/// testing::assert_held(&variant, 0).await;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// When the hold isn't active, or the database can't be reached.
pub async fn expire(hold: &Hold) {
    let run_out = async {
        db::table(Hold::META.table)
            .filter(col("id").eq(hold.id))
            .filter(col("status").eq(HoldStatus::Active))
            .update(values! { expires_at: clock::later(-1)?, updated_at: clock::now()? })
            .await
    };
    let changed = run_out
        .await
        .unwrap_or_else(|e| panic!("hold {} can't be made to run out: {e}", hold.id));
    assert_eq!(
        changed, 1,
        "hold {} isn't active, so it can't run out",
        hold.id
    );
}

/// A [`LowStock`] of variant `variant_id`, with a new id, for a test of its listener: an app can't
/// build an event itself, as they're `#[non_exhaustive]`. `laravel::event::dispatch(low)` runs
/// the listeners.
///
/// ```
/// let low = laravel_inventory::testing::low_stock(7, 2, 5);
/// assert_eq!((low.variant_id, low.available, low.threshold), (7, 2, 5));
/// ```
pub fn low_stock(variant_id: i64, available: i64, threshold: i64) -> LowStock {
    LowStock {
        id: outbox::id(),
        variant_id,
        available,
        threshold,
    }
}

/// Check `variant` has `available` available: on hand less held.
///
/// ```no_run
/// # async fn example(variant: laravel_inventory::Variant) {
/// laravel_inventory::testing::assert_available(&variant, 8).await;
/// # }
/// ```
///
/// # Panics
///
/// When it has another number available, or its stock can't be read.
pub async fn assert_available(variant: &Variant, available: i64) {
    let stock = stock(variant).await;
    assert_eq!(
        stock.available, available,
        "variant {} has {} available ({} on hand, {} held), not {available}",
        variant.id, stock.available, stock.on_hand, stock.held
    );
}

/// Check holds keep `held` of `variant`.
///
/// ```no_run
/// # async fn example(variant: laravel_inventory::Variant) {
/// laravel_inventory::testing::assert_held(&variant, 2).await;
/// # }
/// ```
///
/// # Panics
///
/// When another number is held, or its stock can't be read.
pub async fn assert_held(variant: &Variant, held: i64) {
    let stock = stock(variant).await;
    assert_eq!(
        stock.held, held,
        "variant {} has {} held, not {held}",
        variant.id, stock.held
    );
}

/// Check `variant`'s newest movement with `reason` changed its stock by `change`: held for a
/// `Hold`, `Release` or `Expire`, and on hand for the rest (a `Commit` drops both).
///
/// ```no_run
/// use laravel_inventory::MovementReason;
///
/// # async fn example(variant: laravel_inventory::Variant) {
/// laravel_inventory::testing::assert_moved(&variant, MovementReason::Damage, -2).await;
/// # }
/// ```
///
/// # Panics
///
/// When there's no such movement, it changed stock by another number, or the log can't be read.
pub async fn assert_moved(variant: &Variant, reason: MovementReason, change: i64) {
    let movement = variant
        .movements()
        .filter(Movement::reason.eq(reason))
        .first()
        .await
        .unwrap_or_else(|e| panic!("variant {}'s movements can't be read: {e}", variant.id))
        .unwrap_or_else(|| panic!("variant {} has no {reason:?} movement", variant.id));
    let moved = match reason {
        MovementReason::Hold | MovementReason::Release | MovementReason::Expire => {
            movement.held_change
        }
        _ => movement.on_hand_change,
    };
    assert_eq!(
        moved, change,
        "variant {}'s newest {reason:?} movement ({}) changed it by {moved}, not {change}",
        variant.id, movement.id
    );
}

async fn stock(variant: &Variant) -> crate::Stock {
    variant
        .stock()
        .await
        .unwrap_or_else(|e| panic!("variant {}'s stock can't be read: {e}", variant.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{cart, cluster};
    use crate::{HoldsStock, Inventory};

    #[tokio::test]
    async fn the_checks_read_what_holds_and_adjustments_did() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let variant = variant(10).await;
                assert!(variant.on_sale().await.unwrap());
                assert_moved(&variant, MovementReason::Restock, 10).await;
                cart().await.hold(&variant, 3).await.unwrap();
                assert_held(&variant, 3).await;
                assert_available(&variant, 7).await;
                assert_moved(&variant, MovementReason::Hold, 3).await;
                Inventory::damage(&variant, 2).await.unwrap();
                assert_moved(&variant, MovementReason::Damage, -2).await;
                assert_available(&variant, 5).await;
            })
            .await;
    }

    #[tokio::test]
    async fn an_expired_hold_is_swept() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let variant = variant(10).await;
                let hold = cart().await.hold(&variant, 2).await.unwrap();
                assert_eq!(Inventory::sweep().await.unwrap(), 0);
                expire(&hold).await;
                assert_eq!(Inventory::sweep().await.unwrap(), 1);
                assert_held(&variant, 0).await;
                assert_moved(&variant, MovementReason::Expire, -2).await;
            })
            .await;
    }

    #[tokio::test]
    #[should_panic(expected = "has 10 available (10 on hand, 0 held), not 9")]
    async fn a_failed_check_says_what_it_found() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || assert_available(&variant(10).await, 9).await)
            .await;
    }
}
