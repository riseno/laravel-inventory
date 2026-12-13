//! The stock engine and the `Inventory` facade. Each step's calls are an `impl Inventory` of
//! their own: holds in `hold.rs`, adjustments in `adjust.rs`, both through `change.rs`.

use laravel::db::{self, Builder, Driver};

mod adjust;
#[allow(dead_code, reason = "steps 2 and 4 call the engine")]
pub(crate) mod change;
pub(crate) mod clock;
pub(crate) mod config;
mod hold;

#[allow(unused_imports, reason = "step 4 fills it")]
pub use adjust::*;
pub use config::InventoryConfig;
#[allow(unused_imports, reason = "step 2 fills it")]
pub use hold::*;

/// What changes stock: holds for carts and orders, and adjustments with a reason. Every change is
/// one conditional update of the variant's stock row and a movement in the log, so two servers
/// can't both take the last one.
///
/// ```ignore
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
/// let hold = Inventory::hold(&variant, 2).for_(&cart).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Inventory;

/// The query, reading what's committed: MySQL's plain read would see the transaction's snapshot,
/// which a transaction that read before it locked the stock row took too early.
pub(crate) fn latest<M>(query: Builder<M>) -> laravel::Result<Builder<M>> {
    Ok(match db::default_connection()?.driver() {
        Driver::MySql | Driver::MariaDb => query.shared_lock(),
        Driver::Postgres | Driver::Sqlite => query,
    })
}
