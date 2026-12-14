//! Step 4: `Inventory::restock`, `correct`, `damage`, `returned` and `settings`, through
//! `change::apply`.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, Values, col};
use laravel::model::Model;

use crate::events::outbox;
use crate::integrations::organization;
use crate::models::owner::Owner;
use crate::stock::change::{self, Change, Outcome};
use crate::stock::{Inventory, at_most, clock, latest};
use crate::{Error, Movement, MovementReason, OwnerKey, Stock, StockAdjusted, StockLevel, Variant};

const ATTEMPTS: u32 = 5;

/// The longest idempotency key the movements table takes.
const LONGEST_KEY: usize = 128;

impl Inventory {
    /// Add `quantity` to the variant's on hand, from a delivery.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant) -> laravel::Result<()> {
    /// let movement = Inventory::restock(&variant, 24).because("PO-1042").await?;
    /// assert_eq!(movement.on_hand_change, 24);
    /// # Ok(()) }
    /// ```
    pub fn restock(variant: &Variant, quantity: i64) -> PendingAdjustment {
        PendingAdjustment::new(variant, MovementReason::Restock, quantity)
    }

    /// Set the variant's on hand to `on_hand`, from a count of the shelf. A count that matches
    /// still logs a movement of 0: the stocktake is the record.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant) -> laravel::Result<()> {
    /// let movement = Inventory::correct(&variant, 37).because("stocktake").await?;
    /// assert_eq!(movement.on_hand_after, 37);
    /// # Ok(()) }
    /// ```
    pub fn correct(variant: &Variant, on_hand: i64) -> PendingAdjustment {
        PendingAdjustment::new(variant, MovementReason::Correct, on_hand)
    }

    /// Take `quantity` off the variant's on hand, as broken or lost.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant) -> laravel::Result<()> {
    /// let movement = Inventory::damage(&variant, 2).because("dropped").await?;
    /// assert_eq!(movement.on_hand_change, -2);
    /// # Ok(()) }
    /// ```
    pub fn damage(variant: &Variant, quantity: i64) -> PendingAdjustment {
        PendingAdjustment::new(variant, MovementReason::Damage, quantity)
    }

    /// Put `quantity` back on the variant's on hand, from a customer's return.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, order: impl HoldsStock) -> laravel::Result<()> {
    /// Inventory::returned(&variant, 1).reference(&order).await?;
    /// # Ok(()) }
    /// ```
    pub fn returned(variant: &Variant, quantity: i64) -> PendingAdjustment {
        PendingAdjustment::new(variant, MovementReason::Return, quantity)
    }

    /// Change how the variant is stocked: whether it's tracked, takes backorders, and where it's
    /// low. Only what's set changes, and no stock moves.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant) -> laravel::Result<()> {
    /// let stock = Inventory::settings(&variant).allow_backorder(true).low_stock_at(5).await?;
    /// assert_eq!(stock.low_stock_at, Some(5));
    /// # Ok(()) }
    /// ```
    pub fn settings(variant: &Variant) -> PendingSettings {
        PendingSettings {
            variant: variant.clone(),
            tracked: None,
            allow_backorder: None,
            low_stock_at: None,
        }
    }
}

/// A restock, correction, damage or return to make: give it a note, a reference and a key, then
/// `.await` it for the [`Movement`] it logs. It records [`StockAdjusted`].
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant, order: impl HoldsStock) -> laravel::Result<()> {
/// let movement = Inventory::returned(&variant, 1)
///     .because("wrong size")
///     .reference(&order)
///     .key("return:7")
///     .await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails with [`Error::Invalid`] for a quantity below 1 (a count below 0 for `correct`) or over
/// 1,000,000,000, or a key that's blank or over 128 characters; with [`Error::BelowHeld`] when
/// it would leave less on hand than is held and the variant doesn't allow backorders; with
/// [`Error::KeyReused`] when the key made an adjustment with another reason or quantity; and
/// with [`Error::NotInOrganization`] when an organization is current and the variant is
/// another's. Nothing changes then.
#[derive(Clone, Debug)]
#[must_use = "an adjustment does nothing until it's awaited"]
pub struct PendingAdjustment {
    variant: Variant,
    reason: MovementReason,
    /// The quantity, or for `correct` the count.
    quantity: i64,
    note: Option<String>,
    reference: Option<Owner>,
    key: Option<String>,
}

impl PendingAdjustment {
    fn new(variant: &Variant, reason: MovementReason, quantity: i64) -> Self {
        Self {
            variant: variant.clone(),
            reason,
            quantity,
            note: None,
            reference: None,
            key: None,
        }
    }

    /// Why, as the movement keeps it, such as a purchase order's number.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::restock(&variant, 24).because("PO-1042").await?;
    /// # Ok(()) }
    /// ```
    pub fn because(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// What caused it, such as the order a return came from: the movement keeps its table and
    /// key.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant, order: impl laravel_inventory::HoldsStock) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::returned(&variant, 1).reference(&order).await?;
    /// # Ok(()) }
    /// ```
    pub fn reference<M: Model<Key: OwnerKey>>(mut self, model: &M) -> Self {
        self.reference = Some(Owner::of(model));
        self
    }

    /// Make it once only: a second adjustment of the variant with `key`, from a webhook delivered
    /// twice or another server, changes nothing, records no event, and returns the first's
    /// movement. One with another reason or quantity is refused with [`Error::KeyReused`]. A key
    /// has 1 to 128 characters.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::restock(&variant, 24).key("PO-1042").await?;
    /// laravel_inventory::Inventory::restock(&variant, 24).key("PO-1042").await?; // the same movement
    /// # Ok(()) }
    /// ```
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    async fn adjust(self) -> laravel::Result<Movement> {
        let correct = self.reason == MovementReason::Correct;
        if correct && self.quantity < 0 {
            return Err(Error::invalid(
                "A count can't be below 0.",
                format!(
                    "Inventory::correct(&variant, {}) would count fewer than none, so nothing changed: give the count on the shelf, 0 or more",
                    self.quantity
                ),
            )
            .into());
        }
        if !correct && self.quantity < 1 {
            return Err(Error::invalid(
                "A quantity must be 1 or more.",
                format!(
                    "An adjustment of {} changes nothing: give a quantity of 1 or more, or set the count with Inventory::correct(&variant, on_hand)",
                    self.quantity
                ),
            )
            .into());
        }
        at_most(
            if correct { "A count" } else { "A quantity" },
            self.quantity,
        )?;
        if let Some(key) = &self.key
            && (key.trim().is_empty() || key.chars().count() > LONGEST_KEY)
        {
            return Err(Error::invalid(
                format!("A key must have 1 to {LONGEST_KEY} characters."),
                format!(
                    "The key `{key}` is blank or over {LONGEST_KEY} characters, so nothing changed: give .key(..) 1 to {LONGEST_KEY}, such as \"PO-1042\""
                ),
            )
            .into());
        }
        organization::check(self.variant.organization_id, self.variant.product_id)?;
        let level = change::prepare(self.variant.id).await?;
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            change::lock(&[level]).await?;
            let on_hand = match self.reason {
                MovementReason::Damage => -self.quantity,
                MovementReason::Correct => self.quantity - row(level).await?.on_hand,
                _ => self.quantity,
            };
            let mut adjustment = Change::new(self.reason, on_hand, 0);
            adjustment.note = self.note;
            adjustment.reference = self.reference;
            adjustment.key = self.key.clone();
            match change::apply(level, adjustment).await? {
                Outcome::Moved(movement) => {
                    outbox::record(&StockAdjusted {
                        id: outbox::id(),
                        movement_id: movement.id,
                        variant_id: movement.variant_id,
                        reason: movement.reason,
                        change: movement.on_hand_change,
                        on_hand: movement.on_hand_after,
                    })
                    .await?;
                    Ok(movement)
                }
                Outcome::Repeated(movement) => {
                    // A count compares what it counted: the change to it depends on when.
                    let same = movement.reason == self.reason
                        && if correct {
                            movement.on_hand_after == self.quantity
                        } else {
                            movement.on_hand_change == on_hand
                        };
                    if !same {
                        return Err(Error::KeyReused {
                            key: self.key.clone().unwrap_or_default(),
                        }
                        .into());
                    }
                    Ok(movement)
                }
                Outcome::Refused(row) => Err(Error::BelowHeld {
                    variant_id: row.variant_id,
                    held: row.held,
                    on_hand_after: row.on_hand + on_hand,
                }
                .into()),
            }
        })
        .await
    }
}

impl IntoFuture for PendingAdjustment {
    type Output = laravel::Result<Movement>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.adjust())
    }
}

/// How a variant is stocked, to change: `.await` it for the [`Stock`] after. Settings move no
/// stock, so they log no movement and record no event.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant) -> laravel::Result<()> {
/// let stock = Inventory::settings(&variant).tracked(false).await?;
/// assert!(stock.in_stock());
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails with [`Error::Invalid`] for a `low_stock_at` below 0 or over 1,000,000,000, with
/// [`Error::BelowHeld`] when `allow_backorder(false)` finds more held than on hand, and with
/// [`Error::NotInOrganization`] when an organization is current and the variant is another's.
/// Nothing changes then.
#[derive(Clone, Debug)]
#[must_use = "settings change nothing until they're awaited"]
pub struct PendingSettings {
    variant: Variant,
    tracked: Option<bool>,
    allow_backorder: Option<bool>,
    low_stock_at: Option<Option<i64>>,
}

impl PendingSettings {
    /// Whether it counts stock: one that isn't tracked never runs out, and its holds take none.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::settings(&variant).tracked(false).await?;
    /// # Ok(()) }
    /// ```
    pub const fn tracked(mut self, tracked: bool) -> Self {
        self.tracked = Some(tracked);
        self
    }

    /// Whether more can be held than is on hand, for stock that's on its way.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::settings(&variant).allow_backorder(true).await?;
    /// # Ok(()) }
    /// ```
    pub const fn allow_backorder(mut self, allow: bool) -> Self {
        self.allow_backorder = Some(allow);
        self
    }

    /// Where [`LowStock`](crate::LowStock) is recorded: when available falls to it or below.
    /// `None` records none.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// laravel_inventory::Inventory::settings(&variant).low_stock_at(5).await?;
    /// laravel_inventory::Inventory::settings(&variant).low_stock_at(None).await?;
    /// # Ok(()) }
    /// ```
    pub fn low_stock_at(mut self, threshold: impl Into<Option<i64>>) -> Self {
        self.low_stock_at = Some(threshold.into());
        self
    }

    async fn save(self) -> laravel::Result<Stock> {
        if let Some(Some(threshold)) = self.low_stock_at
            && threshold < 0
        {
            return Err(Error::invalid(
                "A low-stock threshold can't be below 0.",
                format!(
                    "low_stock_at({threshold}) is below 0, so nothing changed: give 0 or more, or None to record no LowStock"
                ),
            )
            .into());
        }
        if let Some(Some(threshold)) = self.low_stock_at {
            at_most("A low-stock threshold", threshold)?;
        }
        organization::check(self.variant.organization_id, self.variant.product_id)?;
        let level = change::prepare(self.variant.id).await?;
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            let set = self.tracked.is_some()
                || self.allow_backorder.is_some()
                || self.low_stock_at.is_some();
            if set {
                let mut values = Values::new().set("updated_at", clock::now()?);
                if let Some(tracked) = self.tracked {
                    values = values.set("tracked", tracked);
                }
                if let Some(allow) = self.allow_backorder {
                    values = values.set("allow_backorder", allow);
                }
                if let Some(threshold) = self.low_stock_at {
                    values = values.set("low_stock_at", threshold);
                }
                let mut update = db::table(StockLevel::META.table).filter(col("id").eq(level));
                if self.allow_backorder == Some(false) {
                    update = update.filter(col("on_hand").ge(col("held")));
                }
                if update.update(values).await? == 0 {
                    let row = row(level).await?;
                    return Err(Error::BelowHeld {
                        variant_id: row.variant_id,
                        held: row.held,
                        on_hand_after: row.on_hand,
                    }
                    .into());
                }
            }
            Ok(Stock::of(&row(level).await?))
        })
        .await
    }
}

impl IntoFuture for PendingSettings {
    type Output = laravel::Result<Stock>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.save())
    }
}

/// The stock row `level` as it is now, in the caller's transaction.
async fn row(level: i64) -> laravel::Result<StockLevel> {
    latest(StockLevel::query().filter(StockLevel::id.eq(level)))?
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("stock row {level} doesn't exist")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{cluster, error, variant};

    #[tokio::test]
    async fn an_adjustment_below_held_is_refused_unless_backorders_are_allowed() {
        let cluster = cluster(1).await;
        cluster
            .on(0, async || {
                let variant = variant().await;
                Inventory::restock(&variant, 10).await.unwrap();
                let level = change::prepare(variant.id).await.unwrap();
                change::apply(level, Change::new(MovementReason::Hold, 0, 8))
                    .await
                    .unwrap();

                let below = |on_hand_after| Error::BelowHeld {
                    variant_id: variant.id,
                    held: 8,
                    on_hand_after,
                };
                let damaged = Inventory::damage(&variant, 3).await.unwrap_err();
                assert_eq!(error(&damaged), below(7));
                let counted = Inventory::correct(&variant, 5).await.unwrap_err();
                assert_eq!(error(&counted), below(5));
                let stock = variant.stock().await.unwrap();
                assert_eq!((stock.on_hand, stock.held), (10, 8));

                Inventory::settings(&variant)
                    .allow_backorder(true)
                    .await
                    .unwrap();
                let movement = Inventory::damage(&variant, 3).await.unwrap();
                assert_eq!((movement.on_hand_after, movement.held_after), (7, 8));

                let refused = Inventory::settings(&variant)
                    .allow_backorder(false)
                    .low_stock_at(2)
                    .await
                    .unwrap_err();
                assert_eq!(error(&refused), below(7));
                let stock = variant.stock().await.unwrap();
                assert!(stock.allow_backorder, "a refused setting changes nothing");
                assert_eq!(stock.low_stock_at, None);
            })
            .await;
    }
}
