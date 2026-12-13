//! Holds: what a cart keeps while it shops and an order keeps until it's paid. Every change takes
//! the stock row's lock first, then its holds, and moves stock only through the engine; every
//! status change is one conditional update, so a hold leaves `Active` once.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, col, values};
use laravel::time::ExactDuration;

use crate::events::outbox;
use crate::integrations::organization;
use crate::models::owner::Owner;
use crate::stock::change::{self, Change, Outcome};
use crate::stock::config::LONGEST_HOLD;
use crate::stock::{Inventory, InventoryConfig, at_most, clock, latest};
use crate::{
    Error, Hold, HoldStatus, HoldsStock, MovementReason, StockCommitted, StockHeld, StockLevel,
    StockReleased, Variant,
};

const ATTEMPTS: u32 = 5;
const HOLDS: &str = "inventory_holds";
/// How many stock rows the sweep takes at a time.
const BATCH: u64 = 100;

impl Inventory {
    /// Hold `quantity` of `variant`, for the owner [`for_`](HoldRequest::for_) names. A hold
    /// *sets* what the owner keeps: holding 3 after holding 2 keeps 3, and starts the time again.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
    /// let hold = Inventory::hold(&variant, 2).for_(&cart).await?;
    /// Inventory::hold(&variant, 3).for_(&cart).expires_in(30.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaited, [`Error::NotEnoughStock`] when the variant has too few available,
    /// [`Error::NotForSale`] when it or its product isn't `Active`, and
    /// [`Error::NotInOrganization`] when an organization is current and the variant is
    /// another's: nothing was held. [`Error::Invalid`] for a quantity below 1 or over
    /// 1,000,000,000, or a time under a second or over 30 days.
    pub fn hold(variant: &Variant, quantity: i64) -> HoldRequest {
        HoldRequest {
            variant: variant.clone(),
            quantity,
        }
    }

    /// Give back every active hold of `owner`, such as a cart that was emptied, in one
    /// transaction. Returns them, `Released`; none is `Ok(vec![])`.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock) -> laravel::Result<()> {
    /// let released = Inventory::release(&cart).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's, when it can't be reached.
    pub async fn release<M: HoldsStock>(owner: &M) -> laravel::Result<Vec<Hold>> {
        end_all(owner.holds(), HoldStatus::Released).await
    }

    /// Sell every active hold of `owner`, such as an order that was paid, in one transaction:
    /// each one's quantity leaves both held and on hand. Returns them, `Committed`; none is
    /// `Ok(vec![])`.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(order: impl HoldsStock) -> laravel::Result<()> {
    /// let sold = Inventory::commit(&order).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::HoldExpired`] when one of the holds ran out of time, and none is committed: hold
    /// again, then commit.
    pub async fn commit<M: HoldsStock>(owner: &M) -> laravel::Result<Vec<Hold>> {
        end_all(owner.holds(), HoldStatus::Committed).await
    }

    /// Move every active hold of `from` to `to`, such as a cart's to its order at checkout, in
    /// one transaction, so nothing can take the stock between them. A variant `to` holds already
    /// gets `from`'s quantity added. Awaits to `to`'s holds that came from `from`, with their
    /// time started again.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock, order: impl HoldsStock) -> laravel::Result<()> {
    /// let holds = Inventory::transfer(&cart, &order).expires_in(60.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaited, [`Error::HoldExpired`] when one of `from`'s holds ran out of time, and nothing
    /// moved: hold again, then transfer. [`Error::Invalid`] when `from` and `to` are one owner,
    /// or for a time under a second or over 30 days.
    pub fn transfer<M: HoldsStock, N: HoldsStock>(from: &M, to: &N) -> PendingTransfer {
        PendingTransfer {
            holds: from.holds(),
            from: Owner::of(from),
            to: Owner::of(to),
            expires_in: None,
        }
    }

    /// Expire the holds whose time is up, giving their stock back: what `inventory:sweep` runs
    /// every minute. Safe on every server at once: each hold expires once. Returns how many
    /// expired. A stock row whose holds it can't expire, such as one whose `held` was edited by
    /// hand, is logged at `error` and skipped, so the rest still expire.
    ///
    /// ```no_run
    /// use laravel_inventory::Inventory;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let expired = Inventory::sweep().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's, when it can't be reached.
    pub async fn sweep() -> laravel::Result<u64> {
        let (mut expired, mut after) = (0, 0);
        loop {
            let levels: Vec<i64> = db::table(HOLDS)
                .distinct()
                .filter(col("status").eq(HoldStatus::Active))
                .filter(col("expires_at").le(clock::now()?))
                .filter(col("stock_level_id").gt(after))
                .order_by("stock_level_id")
                .limit(BATCH)
                .pluck("stock_level_id")
                .await?;
            let Some(&last) = levels.last() else {
                return Ok(expired);
            };
            after = last;
            for level in levels {
                let swept = db::transaction_with_attempts(ATTEMPTS, async move |tx| {
                    // SQLite has no rows to skip, and a read before the first write would leave
                    // that write refused once another sweep writes: it takes the one write lock.
                    if tx.driver() == db::Driver::Sqlite {
                        change::lock(&[level]).await?;
                    } else if StockLevel::query()
                        .filter(StockLevel::id.eq(level))
                        .lock_for_update()
                        .skip_locked()
                        .first()
                        .await?
                        .is_none()
                    {
                        return Ok(0);
                    }
                    let holds = Hold::query()
                        .filter(
                            Hold::stock_level_id.eq(level) & Hold::status.eq(HoldStatus::Active),
                        )
                        .filter(col("expires_at").le(clock::now()?))
                        .oldest(Hold::id);
                    let mut expired = 0;
                    for hold in latest(holds)?.get().await? {
                        if end(&hold, HoldStatus::Expired).await? {
                            expired += 1;
                        }
                    }
                    Ok(expired)
                })
                .await;
                match swept {
                    Ok(swept) => expired += swept,
                    Err(error) => tracing::error!(
                        stock_level_id = level,
                        %error,
                        "The inventory sweep couldn't expire a stock row's holds, and skipped it"
                    ),
                }
            }
        }
    }
}

impl Hold {
    /// Give this hold's stock back, whether or not its time is up. Returns it, `Released`.
    ///
    /// ```no_run
    /// # async fn example(hold: laravel_inventory::Hold) -> laravel::Result<()> {
    /// let hold = hold.release().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::HoldNotActive`] when it was released, expired or committed already, and
    /// [`Error::HoldMoved`] when [`Inventory::transfer`] moved it to another owner since this
    /// value was read.
    pub async fn release(&self) -> laravel::Result<Self> {
        self.finish(HoldStatus::Released).await
    }

    /// Sell this hold: its quantity leaves both held and on hand. Returns it, `Committed`.
    ///
    /// ```no_run
    /// # async fn example(hold: laravel_inventory::Hold) -> laravel::Result<()> {
    /// let sold = hold.commit().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::HoldExpired`] when its time ran out: hold again, then commit.
    /// [`Error::HoldNotActive`] when it was released, expired or committed already, and
    /// [`Error::HoldMoved`] when [`Inventory::transfer`] moved it to another owner since this
    /// value was read.
    pub async fn commit(&self) -> laravel::Result<Self> {
        self.finish(HoldStatus::Committed).await
    }

    async fn finish(&self, status: HoldStatus) -> laravel::Result<Self> {
        let (id, level) = (self.id, self.stock_level_id);
        let owner = Owner {
            kind: self.owner_type.clone(),
            id: self.owner_id,
        };
        db::transaction_with_attempts(ATTEMPTS, async move |_| {
            change::lock(&[level]).await?;
            // A transfer keeps the hold's id, so a value read before it names the old owner.
            let hold = find(id).await?;
            if hold.owner_type != owner.kind || hold.owner_id != owner.id {
                return Err(Error::HoldMoved { hold_id: id }.into());
            }
            if !end(&hold, status).await? {
                return Err(refusal(id).await?);
            }
            find(id).await
        })
        .await
    }
}

/// A hold that needs an owner: [`for_`](Self::for_) names it.
#[derive(Clone, Debug)]
pub struct HoldRequest {
    variant: Variant,
    quantity: i64,
}

impl HoldRequest {
    /// Hold it for `owner`, such as a cart. `for` is a keyword, so it's `for_`.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
    /// let hold = Inventory::hold(&variant, 2).for_(&cart).await?;
    /// # Ok(()) }
    /// ```
    pub fn for_<M: HoldsStock>(self, owner: &M) -> PendingHold {
        PendingHold {
            variant: self.variant,
            quantity: self.quantity,
            owner: Owner::of(owner),
            expires_in: None,
        }
    }
}

/// A hold for an owner, written when it's awaited: to a [`Hold`].
#[derive(Clone, Debug)]
#[must_use = "a hold does nothing until it's awaited"]
pub struct PendingHold {
    variant: Variant,
    quantity: i64,
    owner: Owner,
    expires_in: Option<ExactDuration>,
}

impl PendingHold {
    /// How long it lasts; by default `INVENTORY_HOLD_MINUTES`, 15 minutes.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
    /// Inventory::hold(&variant, 1).for_(&cart).expires_in(30.minutes()).await?;
    /// # Ok(()) }
    /// ```
    pub fn expires_in(mut self, duration: impl Into<ExactDuration>) -> Self {
        self.expires_in = Some(duration.into());
        self
    }

    async fn hold(self) -> laravel::Result<Hold> {
        let quantity = self.quantity;
        if quantity < 1 {
            return Err(Error::invalid(format!(
                "Inventory::hold(&variant, {quantity}) holds nothing: give a quantity of 1 or more, or release the hold with hold.release()"
            ))
            .into());
        }
        at_most("Inventory::hold(&variant, quantity)", quantity)?;
        let seconds = seconds(self.expires_in)?;
        organization::check(self.variant.organization_id, self.variant.product_id)?;
        let variant = self.variant.id;
        if !self.variant.on_sale().await? {
            return Err(Error::NotForSale {
                variant_id: variant,
            }
            .into());
        }
        let level = change::prepare(variant).await?;
        let owner = self.owner;
        db::transaction_with_attempts(ATTEMPTS, async move |_| {
            change::lock(&[level]).await?;
            let row = latest(StockLevel::query().filter(StockLevel::id.eq(level)))?
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg(format!("stock row {level} doesn't exist")))?;
            let key = active_key(&owner, level);
            // `kept` is what the owner's hold has in `held` now; the row's `tracked` says what
            // it keeps from here, so a hold made while untracked starts counting once tracked.
            let (id, kept) = match active(&key).await? {
                Some(hold) if !end(&hold, HoldStatus::Expired).await? => {
                    let updated = db::table(HOLDS)
                        .filter(col("id").eq(hold.id))
                        .filter(col("status").eq(HoldStatus::Active))
                        .update(values! {
                            quantity: quantity,
                            counted: row.tracked,
                            expires_at: clock::later(seconds)?,
                            updated_at: clock::now()?,
                        })
                        .await?;
                    if updated == 0 {
                        return Err(refusal(hold.id).await?);
                    }
                    (hold.id, if hold.counted { hold.quantity } else { 0 })
                }
                _ => {
                    let id = db::table(HOLDS)
                        .insert_get_id(
                            values! {
                                variant_id: variant,
                                stock_level_id: level,
                                owner_type: owner.kind.as_str(),
                                owner_id: owner.id,
                                quantity: quantity,
                                status: HoldStatus::Active,
                                counted: row.tracked,
                                expires_at: clock::later(seconds)?,
                                active_key: key.as_str(),
                                created_at: clock::now()?,
                                updated_at: clock::now()?,
                            },
                            "id",
                        )
                        .await?;
                    (id, 0)
                }
            };
            let keeps = if row.tracked { quantity } else { 0 };
            if let Some(row) = take(level, id, &owner, keeps - kept).await? {
                return Err(Error::NotEnoughStock {
                    variant_id: variant,
                    available: row.on_hand - row.held + kept,
                    requested: quantity,
                }
                .into());
            }
            let hold = find(id).await?;
            outbox::record(&held(&hold)).await?;
            Ok(hold)
        })
        .await
    }
}

impl IntoFuture for PendingHold {
    type Output = laravel::Result<Hold>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.hold())
    }
}

/// A transfer of one owner's holds to another, made when it's awaited: to the holds that came.
#[derive(Clone, Debug)]
#[must_use = "a transfer does nothing until it's awaited"]
pub struct PendingTransfer {
    holds: db::Builder<Hold>,
    from: Owner,
    to: Owner,
    expires_in: Option<ExactDuration>,
}

impl PendingTransfer {
    /// How long the holds last from now; by default `INVENTORY_HOLD_MINUTES`, 15 minutes.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock, order: impl HoldsStock) -> laravel::Result<()> {
    /// Inventory::transfer(&cart, &order).expires_in(60.minutes()).await?;
    /// # Ok(()) }
    /// ```
    pub fn expires_in(mut self, duration: impl Into<ExactDuration>) -> Self {
        self.expires_in = Some(duration.into());
        self
    }

    async fn transfer(self) -> laravel::Result<Vec<Hold>> {
        if self.from == self.to {
            return Err(Error::invalid(
                "Inventory::transfer(&from, &to) needs two owners, and these are one: transfer a cart's holds to its order",
            )
            .into());
        }
        let seconds = seconds(self.expires_in)?;
        let levels = self.holds.clone().pluck(Hold::stock_level_id).await?;
        if levels.is_empty() {
            return Ok(vec![]);
        }
        let (holds, to) = (self.holds, self.to);
        db::transaction_with_attempts(ATTEMPTS, async move |_| {
            change::lock(&levels).await?;
            let holds = holds
                .filter(Hold::stock_level_id.is_in(levels))
                .oldest(Hold::id);
            let mut moved = Vec::new();
            for hold in latest(holds)?.get().await? {
                let key = active_key(&to, hold.stock_level_id);
                let theirs = match active(&key).await? {
                    Some(theirs) if end(&theirs, HoldStatus::Expired).await? => None,
                    theirs => theirs,
                };
                let mine = db::table(HOLDS)
                    .filter(col("id").eq(hold.id))
                    .filter(col("status").eq(HoldStatus::Active))
                    .filter(col("expires_at").gt(clock::now()?));
                let changed = match &theirs {
                    None => {
                        mine.update(values! {
                            owner_type: to.kind.as_str(),
                            owner_id: to.id,
                            active_key: key.as_str(),
                            expires_at: clock::later(seconds)?,
                            updated_at: clock::now()?,
                        })
                        .await?
                    }
                    Some(_) => {
                        mine.update(values! {
                            status: HoldStatus::Released,
                            active_key: None::<String>,
                            updated_at: clock::now()?,
                        })
                        .await?
                    }
                };
                if changed == 0 {
                    return Err(Error::HoldExpired { hold_id: hold.id }.into());
                }
                let Some(theirs) = theirs else {
                    moved.push(hold.id);
                    continue;
                };
                db::table(HOLDS)
                    .filter(col("id").eq(theirs.id))
                    .update(values! {
                        quantity: col("quantity") + hold.quantity,
                        expires_at: clock::later(seconds)?,
                        updated_at: clock::now()?,
                    })
                    .await?;
                // Each keeps its own `counted`: when they differ, `held` takes up what `to`'s
                // hold now keeps and drops what `from`'s kept, so each gives back what it took.
                let delta = (i64::from(theirs.counted) - i64::from(hold.counted)) * hold.quantity;
                if let Some(row) = take(hold.stock_level_id, theirs.id, &to, delta).await? {
                    return Err(Error::NotEnoughStock {
                        variant_id: hold.variant_id,
                        available: row.on_hand - row.held,
                        requested: hold.quantity,
                    }
                    .into());
                }
                moved.push(theirs.id);
            }
            let moved = latest(Hold::query().filter(Hold::id.is_in(moved)).oldest(Hold::id))?
                .get()
                .await?;
            outbox::record_all(&moved.iter().map(held).collect::<Vec<_>>()).await?;
            Ok(moved)
        })
        .await
    }
}

impl IntoFuture for PendingTransfer {
    type Output = laravel::Result<Vec<Hold>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.transfer())
    }
}

/// End each hold `holds` finds as `status`, in one transaction that locks their stock rows
/// first. A commit commits every one, or none when one's time is up.
async fn end_all(holds: db::Builder<Hold>, status: HoldStatus) -> laravel::Result<Vec<Hold>> {
    let levels = holds.clone().pluck(Hold::stock_level_id).await?;
    if levels.is_empty() {
        return Ok(vec![]);
    }
    db::transaction_with_attempts(ATTEMPTS, async move |_| {
        change::lock(&levels).await?;
        let holds = holds
            .filter(Hold::stock_level_id.is_in(levels))
            .oldest(Hold::id);
        let mut ended = Vec::new();
        for hold in latest(holds)?.get().await? {
            if end(&hold, status).await? {
                ended.push(hold.id);
            } else if status == HoldStatus::Committed {
                return Err(Error::HoldExpired { hold_id: hold.id }.into());
            }
        }
        latest(Hold::query().filter(Hold::id.is_in(ended)).oldest(Hold::id))?
            .get()
            .await
    })
    .await
}

/// End `hold`, read under its stock row's lock, as `status`, with one conditional update: an
/// expiry only once its time is up, and a commit only before. Gives a counted hold's stock back
/// through the engine and records the event. `false` when the update changed nothing.
async fn end(hold: &Hold, status: HoldStatus) -> laravel::Result<bool> {
    let update = db::table(HOLDS)
        .filter(col("id").eq(hold.id))
        .filter(col("status").eq(HoldStatus::Active));
    let (update, reason, on_hand) = match status {
        HoldStatus::Expired => (
            update.filter(col("expires_at").le(clock::now()?)),
            MovementReason::Expire,
            0,
        ),
        HoldStatus::Committed => (
            update.filter(col("expires_at").gt(clock::now()?)),
            MovementReason::Commit,
            -hold.quantity,
        ),
        _ => (update, MovementReason::Release, 0),
    };
    let ended = update
        .update(values! {
            status: status,
            active_key: None::<String>,
            updated_at: clock::now()?,
        })
        .await?;
    if ended == 0 {
        return Ok(false);
    }

    if hold.counted {
        let mut change = Change::new(reason, on_hand, -hold.quantity);
        change.hold_id = Some(hold.id);
        change.reference = Some(Owner {
            kind: hold.owner_type.clone(),
            id: hold.owner_id,
        });
        if !matches!(
            change::apply(hold.stock_level_id, change).await?,
            Outcome::Moved(_)
        ) {
            return Err(laravel::Error::msg(format!(
                "hold {} couldn't give back its {}: its stock row {} holds fewer",
                hold.id, hold.quantity, hold.stock_level_id
            )));
        }
    }
    if status == HoldStatus::Committed {
        outbox::record(&StockCommitted {
            id: outbox::id(),
            hold_id: hold.id,
            variant_id: hold.variant_id,
            owner_type: hold.owner_type.clone(),
            owner_id: hold.owner_id,
            quantity: hold.quantity,
        })
        .await?;
    } else {
        outbox::record(&StockReleased {
            id: outbox::id(),
            hold_id: hold.id,
            variant_id: hold.variant_id,
            owner_type: hold.owner_type.clone(),
            owner_id: hold.owner_id,
            quantity: hold.quantity,
            reason,
        })
        .await?;
    }
    Ok(true)
}

/// Change the stock row `level`'s `held` by `delta` for the hold `hold_id`: the row as it is,
/// unchanged, when the stock can't take it.
async fn take(
    level: i64,
    hold_id: i64,
    owner: &Owner,
    delta: i64,
) -> laravel::Result<Option<StockLevel>> {
    if delta == 0 {
        return Ok(None);
    }
    let mut change = Change::new(MovementReason::Hold, 0, delta);
    change.hold_id = Some(hold_id);
    change.reference = Some(owner.clone());
    Ok(match change::apply(level, change).await? {
        Outcome::Refused(row) => Some(row),
        Outcome::Moved(_) | Outcome::Repeated(_) => None,
    })
}

/// Why the hold `id` didn't change: still `Active` means its time ran out.
async fn refusal(id: i64) -> laravel::Result<laravel::Error> {
    Ok(match find(id).await?.status {
        HoldStatus::Active => Error::HoldExpired { hold_id: id },
        status => Error::HoldNotActive {
            hold_id: id,
            status,
        },
    }
    .into())
}

async fn find(id: i64) -> laravel::Result<Hold> {
    latest(Hold::query().filter(Hold::id.eq(id)))?
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("hold {id} doesn't exist")))
}

/// The active hold with `key`, an owner's of one stock row: see [`active_key`].
async fn active(key: &str) -> laravel::Result<Option<Hold>> {
    latest(Hold::query().filter(Hold::active_key.eq(key)))?
        .first()
        .await
}

fn active_key(owner: &Owner, level: i64) -> String {
    format!("{}:{}:{level}", owner.kind, owner.id)
}

fn held(hold: &Hold) -> StockHeld {
    StockHeld {
        id: outbox::id(),
        hold_id: hold.id,
        variant_id: hold.variant_id,
        owner_type: hold.owner_type.clone(),
        owner_id: hold.owner_id,
        quantity: hold.quantity,
        expires_at: hold.expires_at,
    }
}

/// The seconds a hold lasts: `expires_in`, or the configured default.
fn seconds(expires_in: Option<ExactDuration>) -> laravel::Result<i64> {
    let duration = expires_in.unwrap_or_else(|| InventoryConfig::current().hold_for);
    let seconds = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
    if seconds < 1 {
        return Err(Error::invalid(format!(
            "a hold that lasts {duration} runs out at once: give it a second or more, such as .expires_in(15.minutes())"
        ))
        .into());
    }
    if seconds > LONGEST_HOLD {
        return Err(Error::invalid(format!(
            "a hold that lasts {duration} keeps the stock from everyone else for longer than the 30 days a hold can: give it 30 days or less, such as .expires_in(60.minutes())"
        ))
        .into());
    }
    Ok(seconds)
}
