use laravel::db::{self, col};
use laravel::model::{Changes, Draft, Hooks, model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{Error, HoldsStock};

/// Where a hold stands. Only an `Active` hold keeps stock, and it leaves `Active` once.
///
/// ```
/// use laravel_inventory::HoldStatus;
///
/// assert_eq!(serde_json::to_value(HoldStatus::Committed).unwrap(), "committed");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HoldStatus {
    /// Keeping its stock until it expires, is released, or is sold.
    Active,
    /// Given back by its owner.
    Released,
    /// Given back when its time ran out.
    Expired,
    /// Sold: what it kept left the shelf.
    Committed,
}

/// Some of a variant kept for one owner, such as a cart or an order, until it expires, is
/// released, or is sold. An owner has one active hold of a variant: holding again sets its
/// quantity.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(cart: impl HoldsStock) -> laravel::Result<()> {
/// for hold in cart.holds().get().await? {
///     println!("{} of variant {} until {}", hold.quantity, hold.variant_id, hold.expires_at);
/// }
/// # Ok(()) }
/// ```
#[model(table = "inventory_holds", hooks)]
#[non_exhaustive]
pub struct Hold {
    pub id: i64,
    pub variant_id: i64,
    /// The stock row it keeps stock of.
    pub stock_level_id: i64,
    /// The owner's table, such as `carts`.
    pub owner_type: String,
    pub owner_id: i64,
    pub quantity: i64,
    pub status: HoldStatus,
    /// Whether it changed the stock: `false` for a variant that isn't tracked, whose holds
    /// change none.
    #[default]
    pub counted: bool,
    /// When it runs out, by the database's clock.
    pub expires_at: Timestamp,
    /// `{owner_type}:{owner_id}:{stock_level_id}` while it's active, and `None` after, so an
    /// owner has one active hold of a stock row.
    pub active_key: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A hold's quantity is in its stock row's `held`, so only `Inventory` makes and changes one:
/// the model refuses to, and to delete one that's active.
impl Hooks for Hold {
    async fn creating(_draft: &mut Draft<Self>) -> laravel::Result<()> {
        Err(Error::invalid(
            "Stock can't change that way.",
            "A hold is made by owner.hold(&variant, quantity), which takes its stock",
        )
        .into())
    }

    async fn updating(&mut self, _changes: &Changes<Self>) -> laravel::Result<()> {
        Err(Error::invalid(
            "Stock can't change that way.",
            format!(
                "Hold {} changes through its owner: hold again to set its quantity, or use hold.release(), hold.commit() or owner.transfer_holds_to(..)",
                self.id
            ),
        )
        .into())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        if self.status == HoldStatus::Active {
            return Err(Error::invalid(
                "Stock can't change that way.",
                format!(
                    "Hold {} is active, so its stock is still held: release it with hold.release() first",
                    self.id
                ),
            )
            .into());
        }
        Ok(())
    }
}

impl Hold {
    /// Its owner, as an `M`, or `None` when it's held for another model or the owner is gone.
    ///
    /// ```no_run
    /// use laravel::model::model;
    /// use laravel_inventory::prelude::*;
    ///
    /// #[model]
    /// pub struct Cart {
    ///     pub id: u64,
    /// }
    ///
    /// impl HoldsStock for Cart {}
    ///
    /// # async fn example(hold: Hold) -> laravel::Result<()> {
    /// if let Some(cart) = hold.owner::<Cart>().await? {
    ///     println!("held for cart {}", cart.id);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn owner<M: HoldsStock>(&self) -> laravel::Result<Option<M>> {
        if self.owner_type != M::META.table {
            return Ok(None);
        }
        db::table(M::META.table)
            .filter(col(M::META.key.name()).eq(self.owner_id))
            .first::<M>()
            .await
    }
}
