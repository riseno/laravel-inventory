//! Holds: what a cart keeps while it shops and an order keeps until it's paid, through
//! [`HoldsStock`]'s calls. Every change takes the stock row's lock first, then its holds, and
//! moves stock only through the engine; every status change is one conditional update, so a hold
//! leaves `Active` once.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, col, values};
use laravel::time::ExactDuration;

#[cfg(doc)]
use crate::HoldsStock;
use crate::events::outbox;
use crate::integrations::organization;
use crate::models::owner::Owner;
use crate::stock::change::{self, Change, Outcome};
use crate::stock::config::LONGEST_HOLD;
use crate::stock::{Inventory, InventoryConfig, at_most, clock, latest};
use crate::{
    Error, Hold, HoldStatus, MovementReason, StockCommitted, StockHeld, StockLevel, StockReleased,
    Variant,
};

const ATTEMPTS: u32 = 5;
const HOLDS: &str = "inventory_holds";
/// How many stock rows the sweep takes at a time.
const BATCH: u64 = 100;

impl Inventory {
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
    /// [`Error::HoldMoved`] when [`transfer_holds_to`](HoldsStock::transfer_holds_to) moved it to
    /// another owner since this value was read.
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
    /// [`Error::HoldMoved`] when [`transfer_holds_to`](HoldsStock::transfer_holds_to) moved it to
    /// another owner since this value was read.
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

/// A hold for an owner, written when it's awaited: to a [`Hold`].
/// [`HoldsStock::hold`] starts one.
#[derive(Clone, Debug)]
#[must_use = "a hold does nothing until it's awaited"]
pub struct PendingHold {
    variant: Variant,
    quantity: i64,
    owner: Owner,
    expires_in: Option<ExactDuration>,
    organization: Option<i64>,
}

impl PendingHold {
    pub(crate) fn new(owner: Owner, variant: &Variant, quantity: i64) -> Self {
        Self {
            variant: variant.clone(),
            quantity,
            owner,
            expires_in: None,
            organization: None,
        }
    }

    /// How long it lasts; by default `INVENTORY_HOLD_MINUTES`, 15 minutes.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
    /// cart.hold(&variant, 1).expires_in(30.minutes()).await?;
    /// # Ok(()) }
    /// ```
    pub fn expires_in(mut self, duration: impl Into<ExactDuration>) -> Self {
        self.expires_in = Some(duration.into());
        self
    }

    /// Hold it only when the variant is `organization`'s, checked as the current organization
    /// is: for a storefront's guest, who has no organization current, buying from one shop.
    /// Another's variant is [`Error::NotInOrganization`], and nothing was held.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    /// use laravel_organization::Organization;
    ///
    /// # async fn example(cart: impl HoldsStock, variant: Variant, shop: Organization) -> laravel::Result<()> {
    /// cart.hold(&variant, 1).in_organization(&shop).await?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "organization")]
    pub fn in_organization(mut self, organization: &laravel_organization::Organization) -> Self {
        self.organization = Some(organization.id);
        self
    }

    async fn hold(self) -> laravel::Result<Hold> {
        let quantity = self.quantity;
        if quantity < 1 {
            return Err(Error::invalid(
                "A quantity must be 1 or more.",
                format!(
                    "cart.hold(&variant, {quantity}) holds nothing, so nothing changed: give a quantity of 1 or more, or release the hold with cart.release().only(&variant)"
                ),
            )
            .into());
        }
        at_most("A quantity", quantity)?;
        let seconds = seconds(self.expires_in)?;
        let organization = self
            .organization
            .unwrap_or_else(organization::current_organization);
        organization::check_in(
            organization,
            self.variant.organization_id,
            self.variant.product_id,
        )?;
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

/// A release of an owner's holds, made when it's awaited: to the holds released.
/// [`HoldsStock::release`] starts one.
#[derive(Clone, Debug)]
#[must_use = "a release does nothing until it's awaited"]
pub struct PendingRelease {
    holds: db::Builder<Hold>,
}

impl PendingRelease {
    pub(crate) const fn new(holds: db::Builder<Hold>) -> Self {
        Self { holds }
    }

    /// Release only the hold of `variant`, such as a line taken out of a cart. With none, it's
    /// `Ok(vec![])`.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock, variant: Variant) -> laravel::Result<()> {
    /// cart.release().only(&variant).await?;
    /// # Ok(()) }
    /// ```
    pub fn only(self, variant: &Variant) -> Self {
        Self::new(self.holds.filter(Hold::variant_id.eq(variant.id)))
    }
}

impl IntoFuture for PendingRelease {
    type Output = laravel::Result<Vec<Hold>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(end_all(self.holds, HoldStatus::Released))
    }
}

/// A transfer of one owner's holds to another, made when it's awaited: to the holds that came.
/// [`HoldsStock::transfer_holds_to`] starts one.
#[derive(Clone, Debug)]
#[must_use = "a transfer does nothing until it's awaited"]
pub struct PendingTransfer {
    holds: db::Builder<Hold>,
    from: Owner,
    to: Owner,
    expires_in: Option<ExactDuration>,
}

impl PendingTransfer {
    pub(crate) const fn new(holds: db::Builder<Hold>, from: Owner, to: Owner) -> Self {
        Self {
            holds,
            from,
            to,
            expires_in: None,
        }
    }

    /// How long the holds last from now; by default `INVENTORY_HOLD_MINUTES`, 15 minutes.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(cart: impl HoldsStock, order: impl HoldsStock) -> laravel::Result<()> {
    /// cart.transfer_holds_to(&order).expires_in(60.minutes()).await?;
    /// # Ok(()) }
    /// ```
    pub fn expires_in(mut self, duration: impl Into<ExactDuration>) -> Self {
        self.expires_in = Some(duration.into());
        self
    }

    async fn transfer(self) -> laravel::Result<Vec<Hold>> {
        if self.from == self.to {
            return Err(Error::invalid(
                "Holds can't move to the owner that has them.",
                "owner.transfer_holds_to(&to) needs two owners, and these are one, so nothing moved: transfer a cart's holds to its order",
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
pub(crate) async fn end_all(
    holds: db::Builder<Hold>,
    status: HoldStatus,
) -> laravel::Result<Vec<Hold>> {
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

/// Sell `owner`'s active holds, which `holds` finds, as [`end_all`] does. Nothing sold is a
/// payment sent twice, unless the last of the owner's holds to end expired: the sweep got to
/// them first, so it's [`Error::HoldExpired`], as it is before the sweep.
pub(crate) async fn commit_all(
    owner: Owner,
    holds: db::Builder<Hold>,
) -> laravel::Result<Vec<Hold>> {
    let sold = end_all(holds, HoldStatus::Committed).await?;
    if !sold.is_empty() {
        return Ok(sold);
    }
    let last = Hold::query()
        .filter(Hold::owner_type.eq(owner.kind) & Hold::owner_id.eq(owner.id))
        .latest(Hold::updated_at)
        .latest(Hold::id);
    match latest(last)?.first().await? {
        Some(hold) if hold.status == HoldStatus::Expired => {
            Err(Error::HoldExpired { hold_id: hold.id }.into())
        }
        _ => Ok(sold),
    }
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
        return Err(Error::invalid(
            "A hold must last at least a second.",
            format!(
                "a hold that lasts {duration} runs out at once, so nothing changed: give it a second or more, such as .expires_in(15.minutes())"
            ),
        )
        .into());
    }
    if seconds > LONGEST_HOLD {
        return Err(Error::invalid(
            "A hold can last at most 30 days.",
            format!(
                "a hold that lasts {duration} keeps the stock from everyone else for longer than the 30 days a hold can, so nothing changed: give it 30 days or less, such as .expires_in(60.minutes())"
            ),
        )
        .into());
    }
    Ok(seconds)
}
