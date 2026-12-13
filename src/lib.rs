#![doc = include_str!("../README.md")]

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
pub use models::*;
pub use service_provider::InventoryServiceProvider;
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
