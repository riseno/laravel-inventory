use laravel::db::{self, Json};
use laravel::model::{BelongsTo, BelongsToMany, Draft, Hooks, model};
use laravel::time::Timestamp;
use laravel_currency::Prices;

use crate::integrations::organization::current_organization;
use crate::{Movement, OptionValue, Product, ProductStatus, Stock, StockLevel};

/// One thing on the shelf: a mix of its product's option values, with a SKU, a price list, a
/// compare-at price, a weight, a size and a status. Its stock is [`stock`](Self::stock), and its
/// log [`movements`](Self::movements).
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant) -> laravel::Result<()> {
/// let price = variant.price.get("EUR").unwrap_or(variant.price.base());
/// println!("{} at {price}: {} available", variant.title, variant.stock().await?.available);
/// # Ok(()) }
/// ```
#[model(table = "inventory_variants", hooks)]
#[non_exhaustive]
pub struct Variant {
    pub id: i64,
    /// The organization it belongs to, `0` without the `organization` feature: its product's.
    #[default]
    pub organization_id: i64,
    pub product_id: i64,
    /// Unique in the organization, or `None` until it's set.
    pub sku: Option<String>,
    /// Its values joined by ` / `, such as `S / Red`, or the product's title for a product with
    /// no options.
    pub title: String,
    /// Its option value ids, sorted and joined by commas, so no two variants of a product have the
    /// same values: empty for a product with no options.
    #[default]
    pub signature: String,
    /// Its place among the product's variants, from 0.
    #[default]
    pub position: i64,
    /// Its price, with any set in other currencies.
    #[embed]
    pub price: Prices,
    /// The "was" price, shown struck through, if any.
    pub compare_at: Option<Json<Prices>>,
    pub weight_grams: Option<i64>,
    pub length_mm: Option<i64>,
    pub width_mm: Option<i64>,
    pub height_mm: Option<i64>,
    #[default]
    pub status: ProductStatus,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[belongs_to]
    pub product: BelongsTo<Product>,
    /// The option values it's a mix of.
    #[belongs_to_many(
        table = "inventory_variant_values",
        foreign_join_key = "variant_id",
        related_join_key = "value_id"
    )]
    pub values: BelongsToMany<OptionValue>,
}

/// A new variant belongs to the current organization, unless the create names one.
impl Hooks for Variant {
    async fn creating(draft: &mut Draft<Self>) -> laravel::Result<()> {
        if draft.get(Self::organization_id).is_none() {
            draft.set(Self::organization_id, current_organization());
        }
        Ok(())
    }
}

impl Variant {
    /// Its stock now: on hand, held and available, and how it's stocked. A variant that was
    /// never stocked has 0, tracked, with no backorders.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// let stock = variant.stock().await?;
    /// if !stock.in_stock() {
    ///     println!("Sold out");
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn stock(&self) -> laravel::Result<Stock> {
        Ok(StockLevel::query()
            .filter(StockLevel::variant_id.eq(self.id) & StockLevel::location_id.eq(0))
            .first()
            .await?
            .map_or_else(Stock::default, |level| Stock::of(&level)))
    }

    /// Whether it's on sale: it and its product are both `Active`. A hold refuses one that isn't.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// if !variant.on_sale().await? {
    ///     println!("Not available");
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn on_sale(&self) -> laravel::Result<bool> {
        if self.status != ProductStatus::Active {
            return Ok(false);
        }
        Ok(self
            .product()
            .first()
            .await?
            .is_some_and(|product| product.status == ProductStatus::Active))
    }

    /// Its stock log, newest first: a query, so `.limit(20)`, `.paginate(..)` and filters such as
    /// `Movement::reason.eq(MovementReason::Damage)` work on it.
    ///
    /// ```no_run
    /// # async fn example(variant: laravel_inventory::Variant) -> laravel::Result<()> {
    /// for movement in variant.movements().limit(20).get().await? {
    ///     println!("{:?} {:+}, {} on hand", movement.reason, movement.on_hand_change, movement.on_hand_after);
    /// }
    /// # Ok(()) }
    /// ```
    pub fn movements(&self) -> db::Builder<Movement> {
        Movement::query()
            .filter(Movement::variant_id.eq(self.id))
            .latest(Movement::id)
    }
}
