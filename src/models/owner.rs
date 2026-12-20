use std::future::Future;

use laravel::model::Model;

use crate::stock::hold::commit_all;
use crate::{Hold, HoldStatus, PendingHold, PendingRelease, PendingTransfer, Variant};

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
/// # async fn example(cart: Cart, variant: Variant) -> laravel::Result<()> {
/// cart.hold(&variant, 2).await?;
/// assert_eq!(cart.holds().count().await?, 1);
/// # Ok(()) }
/// ```
///
/// An owner has one hold of each variant. Every call here is safe to send twice: a second
/// release, commit or transfer finds nothing left and returns `Ok(vec![])`. A commit after the
/// sweep expired the holds is [`Error::HoldExpired`](crate::Error::HoldExpired), not a replay.
pub trait HoldsStock: Model<Key: OwnerKey> {
    /// Hold `quantity` of `variant`. A hold *sets* what the owner keeps: holding 3 after holding
    /// 2 keeps 3, keeps the hold's id, and starts the time again. Awaited, to the [`Hold`].
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
    /// let hold = cart.hold(&variant, 2).await?;
    /// cart.hold(&variant, 3).expires_in(30.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaited, [`Error::NotEnoughStock`](crate::Error::NotEnoughStock) when the variant has too
    /// few available, [`Error::NotForSale`](crate::Error::NotForSale) when it or its product
    /// isn't `Active`, and [`Error::NotInOrganization`](crate::Error::NotInOrganization) when an
    /// organization is current, or [`in_organization`](PendingHold::in_organization) names one,
    /// and the variant is another's: nothing was held. [`Error::Invalid`](crate::Error::Invalid)
    /// for a quantity below 1 or over 1,000,000,000, or a time under a second or over 30 days.
    fn hold(&self, variant: &Variant, quantity: i64) -> PendingHold {
        PendingHold::new(Owner::of(self), variant, quantity)
    }

    /// Its active hold of `variant`, or `None`: how a cart line finds its hold. A transfer keeps
    /// a hold's id and changes its owner, so an id kept from before can name an order's hold.
    ///
    /// ```no_run
    /// # async fn example(cart: impl laravel_inventory::HoldsStock, variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// if let Some(line) = cart.hold_of(&variant).await? {
    ///     println!("{} until {}", line.quantity, line.expires_at);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's, when it can't be reached.
    fn hold_of(
        &self,
        variant: &Variant,
    ) -> impl Future<Output = laravel::Result<Option<Hold>>> + Send {
        self.holds().filter(Hold::variant_id.eq(variant.id)).first()
    }

    /// Give back its active holds, such as a cart that was emptied, in one transaction, or one
    /// variant's with [`only`](PendingRelease::only). Awaited, to them, `Released`; none is
    /// `Ok(vec![])`.
    ///
    /// ```no_run
    /// # async fn example(cart: impl laravel_inventory::HoldsStock) -> laravel::Result<()> {
    /// let released = cart.release().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaited, the database's, when it can't be reached.
    fn release(&self) -> PendingRelease {
        PendingRelease::new(self.holds())
    }

    /// Sell its active holds, such as an order that was paid, in one transaction: each one's
    /// quantity leaves both held and on hand. Returns them, `Committed`; none is `Ok(vec![])`,
    /// such as a payment sent twice.
    ///
    /// ```no_run
    /// # async fn example(order: impl laravel_inventory::HoldsStock) -> laravel::Result<()> {
    /// let sold = order.commit().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::HoldExpired`](crate::Error::HoldExpired) when one of the holds ran out of time,
    /// and none is committed, or when it has none left and the last to end expired, as the sweep
    /// leaves them: hold again, then commit.
    fn commit(&self) -> impl Future<Output = laravel::Result<Vec<Hold>>> + Send {
        commit_all(Owner::of(self), self.holds())
    }

    /// Move its active holds to `to`, such as a cart's to its order at checkout, in one
    /// transaction, so nothing can take the stock between them. A variant `to` holds already gets
    /// the quantity added. Awaited, to `to`'s holds that came, with their time started again.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock, order: impl HoldsStock) -> laravel::Result<()> {
    /// let holds = cart.transfer_holds_to(&order).expires_in(60.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaited, [`Error::HoldExpired`](crate::Error::HoldExpired) when one of the holds ran out
    /// of time, and nothing moved: hold again, then transfer.
    /// [`Error::Invalid`](crate::Error::Invalid) when `to` is this owner, or for a time under a
    /// second or over 30 days.
    fn transfer_holds_to<N: HoldsStock>(&self, to: &N) -> PendingTransfer {
        PendingTransfer::new(self.holds(), Owner::of(self), Owner::of(to))
    }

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
