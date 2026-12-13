//! Products, options, variants and stock for Laravel Rust apps: holds that never oversell across
//! servers and expire by the database clock, adjustments in an append-only movement log, and
//! stock events through an outbox.
//!
//! ```ignore
//! use laravel_inventory::prelude::*;
//!
//! # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
//! if variant.stock().await?.can_hold(2) {
//!     Inventory::hold(&variant, 2).for_(&cart).expires_in(30.minutes()).await?;
//! }
//! # Ok(()) }
//! ```

mod console;
mod error;
mod events;
mod integrations;
mod models;
mod service_provider;
mod stock;
pub mod testing;

#[cfg(test)]
extern crate self as laravel_inventory;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

pub use error::{Error, InventoryError};
pub use events::{
    Inbox, InventoryEvent, LowStock, Outbox, StockAdjusted, StockCommitted, StockHeld,
    StockReleased,
};
#[allow(unused_imports, reason = "step 3 fills it")]
pub use models::*;
pub use service_provider::InventoryServiceProvider;
#[allow(unused_imports, reason = "steps 2 and 4 fill it")]
pub use stock::*;

/// What most code needs: `use laravel_inventory::prelude::*;`, with laravel-currency's `Money`,
/// `Prices`, `Currency` and `Rounding`, and `ToSpan` for `30.minutes()`, beside the package's own.
pub mod prelude {
    pub use crate::{
        Error, Hold, HoldStatus, HoldsStock, Inventory, InventoryError, InventoryServiceProvider,
        Movement, MovementReason, OptionValue, Product, ProductOption, ProductStatus, Stock,
        StockLevel, Variant,
    };
    pub use laravel::time::ToSpan;
    pub use laravel_currency::{Currency, Money, Prices, Rounding};
}
