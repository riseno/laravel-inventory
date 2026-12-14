use laravel::model::{Changes, Hooks, model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::Error;

/// Why stock moved.
///
/// ```
/// use laravel_inventory::MovementReason;
///
/// assert_eq!(serde_json::to_value(MovementReason::Restock).unwrap(), "restock");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MovementReason {
    /// A hold took stock, or changed what it keeps.
    Hold,
    /// A hold was released by its owner.
    Release,
    /// A hold's time ran out.
    Expire,
    /// A hold was sold: held and on hand both dropped.
    Commit,
    /// Stock arrived.
    Restock,
    /// On hand was set from a count.
    Correct,
    /// Stock was damaged or lost.
    Damage,
    /// Stock came back from a customer.
    Return,
}

/// One row of the append-only stock log: a change to a stock row's `on_hand` or `held`, with a
/// reason and the totals after it. A movement is never changed or deleted: a mistake is
/// corrected by a new one, such as `Inventory::correct(..)`.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant) -> laravel::Result<()> {
/// let damaged = variant.movements().filter(Movement::reason.eq(MovementReason::Damage)).get().await?;
/// # Ok(()) }
/// ```
#[model(table = "inventory_movements", hooks)]
#[non_exhaustive]
pub struct Movement {
    pub id: i64,
    pub stock_level_id: i64,
    pub variant_id: i64,
    pub reason: MovementReason,
    /// What on hand changed by, below 0 for a sale or damage.
    pub on_hand_change: i64,
    /// What held changed by.
    pub held_change: i64,
    /// On hand after it.
    pub on_hand_after: i64,
    /// Held after it.
    pub held_after: i64,
    /// The hold that moved it, for a hold's movement.
    pub hold_id: Option<i64>,
    /// The table of what caused it, such as an order's, given by `.reference(&order)`.
    pub reference_type: Option<String>,
    pub reference_id: Option<i64>,
    /// Why, in words, given by `.because(..)`.
    pub note: Option<String>,
    /// The key that makes it once only: a second adjustment with the key returns this movement.
    pub idempotency_key: Option<String>,
    pub created_at: Timestamp,
}

/// The log is append-only, so the model refuses to change or delete a movement.
impl Hooks for Movement {
    async fn updating(&mut self, _changes: &Changes<Self>) -> laravel::Result<()> {
        Err(append_only(self.id).into())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        Err(append_only(self.id).into())
    }
}

fn append_only(id: i64) -> Error {
    Error::invalid(
        "The stock log can't change.",
        format!(
            "Movement {id} can't change: the log is append-only, so write a correcting adjustment, such as Inventory::correct(..)"
        ),
    )
}
