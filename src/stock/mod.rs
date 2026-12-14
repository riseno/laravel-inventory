//! The stock engine and the `Inventory` facade: holds, which `HoldsStock` starts, in `hold.rs`,
//! and adjustments in `adjust.rs`, both through `change.rs`.

use laravel::db::{self, Builder, Driver};

use crate::Error;

mod adjust;
pub(crate) mod change;
pub(crate) mod clock;
pub(crate) mod config;
pub(crate) mod hold;

pub use adjust::*;
pub use config::InventoryConfig;
pub use hold::*;

/// What changes stock besides holds, which a cart or order makes through
/// [`HoldsStock`](crate::HoldsStock): adjustments with a reason, a variant's stock settings, and
/// the sweep. Every change is one conditional update of the variant's stock row and a movement in
/// the log, so two servers can't both take the last one.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant) -> laravel::Result<()> {
/// Inventory::restock(&variant, 24).because("PO-1042").await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Inventory;

/// The most one hold, adjustment, count or opening stock can be, and the highest `low_stock_at`:
/// far enough under a `bigint`'s limit that a stock row's sums can't overflow it.
pub(crate) const MOST: i64 = 1_000_000_000;

/// [`Error::Invalid`] when `quantity`, which `what` names, such as "A quantity", is over [`MOST`].
pub(crate) fn at_most(what: &str, quantity: i64) -> Result<(), Error> {
    if quantity > MOST {
        return Err(Error::invalid(
            format!("{what} can't be over 1,000,000,000."),
            format!(
                "{what} is {quantity}, over the 1,000,000,000 a call can take, so nothing changed: give 1,000,000,000 or fewer"
            ),
        ));
    }
    Ok(())
}

/// The query, reading what's committed: MySQL's plain read would see the transaction's snapshot,
/// which a transaction that read before it locked the stock row took too early.
pub(crate) fn latest<M>(query: Builder<M>) -> laravel::Result<Builder<M>> {
    Ok(match db::default_connection()?.driver() {
        Driver::MySql | Driver::MariaDb => query.shared_lock(),
        Driver::Postgres | Driver::Sqlite => query,
    })
}
