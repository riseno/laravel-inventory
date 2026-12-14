use laravel::model::{Changes, Draft, Hooks, model};
use laravel::time::Timestamp;

use crate::Error;

/// One variant's stock at one location: every variant's is location 0 until locations come.
/// `on_hand` and `held` change only through `Inventory`, which writes a movement for each
/// change, so the model refuses to change them itself; the settings, such as `low_stock_at`,
/// change through `Inventory::settings(&variant)`.
///
/// ```no_run
/// use laravel_inventory::StockLevel;
///
/// # async fn example() -> laravel::Result<()> {
/// let short = StockLevel::query().filter(StockLevel::on_hand.le(0)).count().await?;
/// # Ok(()) }
/// ```
#[model(table = "inventory_stock_levels", hooks)]
#[non_exhaustive]
pub struct StockLevel {
    pub id: i64,
    pub variant_id: i64,
    /// `0` until locations come.
    #[default]
    pub location_id: i64,
    /// What's on the shelf, sold or not.
    #[default]
    pub on_hand: i64,
    /// What holds keep of it for carts and orders.
    #[default]
    pub held: i64,
    /// Whether it counts stock: one that doesn't never runs out.
    #[default]
    pub tracked: bool,
    /// Whether more can be held than is on hand.
    #[default]
    pub allow_backorder: bool,
    /// Where [`LowStock`](crate::LowStock) is recorded: when available falls to it or below.
    pub low_stock_at: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// `on_hand` and `held` change through `Inventory` only, which writes each change to the log: a
/// row starts at 0, and the model won't change them.
impl Hooks for StockLevel {
    async fn creating(draft: &mut Draft<Self>) -> laravel::Result<()> {
        let stocked = |column| draft.get(column).is_some_and(|n| *n != 0);
        if stocked(Self::on_hand) || stocked(Self::held) {
            return Err(Error::invalid(
                "Stock can't change that way.",
                "A stock row starts at 0 on hand and 0 held, as the movement log would miss anything else: make it, then use Inventory::restock(..)",
            )
            .into());
        }
        Ok(())
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes.has(Self::on_hand) || changes.has(Self::held) {
            return Err(Error::invalid(
                "Stock can't change that way.",
                format!(
                    "Stock row {} can't change on hand or held itself, as the movement log would miss it: use Inventory::restock(..), Inventory::correct(..) or cart.hold(..)",
                    self.id
                ),
            )
            .into());
        }
        Ok(())
    }
}

/// What [`Variant::stock`](crate::Variant::stock) reads: on hand, held, available, and how the
/// variant is stocked. A handler can return it as JSON.
///
/// ```
/// use laravel_inventory::Stock;
///
/// let none = Stock::default();
/// assert_eq!(none.available, 0);
/// assert!(!none.in_stock());
/// assert_eq!(
///     serde_json::to_string(&none).unwrap(),
///     r#"{"on_hand":0,"held":0,"available":0,"tracked":true,"allow_backorder":false,"low_stock_at":null}"#
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct Stock {
    /// What's on the shelf, sold or not.
    pub on_hand: i64,
    /// What holds keep of it.
    pub held: i64,
    /// `on_hand - held`, below 0 only when backorders are allowed.
    pub available: i64,
    /// Whether it counts stock: one that doesn't never runs out.
    pub tracked: bool,
    /// Whether more can be held than is on hand.
    pub allow_backorder: bool,
    /// Where [`LowStock`](crate::LowStock) is recorded.
    pub low_stock_at: Option<i64>,
}

/// A variant never stocked: 0, tracked, with no backorders.
impl Default for Stock {
    fn default() -> Self {
        Self {
            on_hand: 0,
            held: 0,
            available: 0,
            tracked: true,
            allow_backorder: false,
            low_stock_at: None,
        }
    }
}

impl Stock {
    pub(crate) const fn of(level: &StockLevel) -> Self {
        Self {
            on_hand: level.on_hand,
            held: level.held,
            available: level.on_hand - level.held,
            tracked: level.tracked,
            allow_backorder: level.allow_backorder,
            low_stock_at: level.low_stock_at,
        }
    }

    /// Whether a hold of `quantity` would be taken now: the variant isn't tracked, takes
    /// backorders, or has that many available. Another server can take them first, so a hold can
    /// still refuse.
    ///
    /// ```
    /// use laravel_inventory::Stock;
    ///
    /// assert!(!Stock::default().can_hold(1));
    /// ```
    #[must_use]
    pub const fn can_hold(&self, quantity: i64) -> bool {
        !self.tracked || self.allow_backorder || self.available >= quantity
    }

    /// Whether one can be held now: [`can_hold(1)`](Self::can_hold).
    ///
    /// ```
    /// use laravel_inventory::Stock;
    ///
    /// assert!(!Stock::default().in_stock());
    /// ```
    #[must_use]
    pub const fn in_stock(&self) -> bool {
        self.can_hold(1)
    }
}
