//! The catalogue's models, the stock rows, holds and the movement log.

mod catalogue;
mod hold;
mod movement;
mod option;
pub(crate) mod owner;
mod product;
mod stock_level;
mod variant;

pub use hold::{Hold, HoldStatus};
pub use movement::{Movement, MovementReason};
pub use option::{OptionValue, ProductOption};
pub use owner::{HoldsStock, OwnerKey};
pub use product::{Product, ProductStatus};
pub use stock_level::{Stock, StockLevel};
pub use variant::Variant;

#[allow(unused_imports, reason = "step 3 fills it")]
pub use catalogue::*;
