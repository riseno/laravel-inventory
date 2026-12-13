use laravel::model::Model;

use crate::{Hold, HoldStatus};

/// Who holds stock: the model's table and key. A movement's reference is one too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) kind: String,
    pub(crate) id: i64,
}

impl Owner {
    /// The owner that `model` is.
    pub(crate) fn of<M: Model<Key: OwnerKey>>(model: &M) -> Self {
        Self {
            kind: M::META.table.to_owned(),
            id: M::META.key.get(model).to_i64(),
        }
    }
}

/// The key of a model that holds stock: the `u64` that `laravel new` generates, or an `i64`. A
/// hold keeps it as an `i64`.
///
/// ```
/// use laravel_inventory::OwnerKey;
///
/// assert_eq!(42_u64.to_i64(), 42);
/// ```
pub trait OwnerKey: Copy + Send + Sync + 'static + private::Sealed {
    /// The key as a hold keeps it.
    fn to_i64(self) -> i64;
}

impl OwnerKey for i64 {
    fn to_i64(self) -> i64 {
        self
    }
}

// A bijection, so a key past `i64::MAX`, which no database's sequence reaches, still names one
// model.
impl OwnerKey for u64 {
    fn to_i64(self) -> i64 {
        self.cast_signed()
    }
}

mod private {
    pub trait Sealed {}
    impl Sealed for i64 {}
    impl Sealed for u64 {}
}

/// A model that holds stock, such as a cart or an order, as Cashier's `Billable` is. Implement
/// it with an empty `impl`:
///
/// ```ignore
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
/// # async fn example(cart: Cart, variant: Variant) -> laravel::Result<()> {
/// Inventory::hold(&variant, 2).for_(&cart).await?;
/// assert_eq!(cart.holds().count().await?, 1);
/// # Ok(()) }
/// ```
pub trait HoldsStock: Model<Key: OwnerKey> {
    /// Its active holds: a query, so `.get()`, `.count()` and filters work on it. One whose time
    /// ran out since the last sweep is still `Active` here, and refuses to commit.
    ///
    /// ```no_run
    /// # async fn example(cart: impl laravel_inventory::HoldsStock) -> laravel::Result<()> {
    /// let lines = cart.holds().get().await?;
    /// # Ok(()) }
    /// ```
    fn holds(&self) -> laravel::db::Builder<Hold> {
        let owner = Owner::of(self);
        Hold::query().filter(
            Hold::owner_type.eq(owner.kind)
                & Hold::owner_id.eq(owner.id)
                & Hold::status.eq(HoldStatus::Active),
        )
    }
}
