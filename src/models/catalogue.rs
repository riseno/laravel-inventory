//! `Product::make(..)`, the builder that writes a product, its options and the variants they
//! make, and the catalogue's lookups: `product.variant(..)`, `product.add_value(..)`,
//! `Variant::find_by_sku(..)`, `Product::find_by_handle(..)` and `Product::active()`.

use std::collections::HashSet;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, Json, col, values};
use laravel::str::Str;
use laravel_currency::{Money, Prices};

use crate::events::outbox;
use crate::integrations::organization::{self, current_organization};
use crate::stock::change::{self, Change, Outcome};
use crate::stock::{self, clock, latest};
use crate::{
    Error, MovementReason, OptionValue, Product, ProductOption, ProductStatus, StockAdjusted,
    StockLevel, Variant,
};

/// The most variants a product can have.
const MOST_VARIANTS: u64 = 2048;

/// How many times a write runs again after a deadlock or serialization failure.
const ATTEMPTS: u32 = 5;

/// How many times a product with a default handle takes the next free one after another server
/// took it first.
const HANDLE_ATTEMPTS: u32 = 32;

/// The longest SKU the variants table takes.
const LONGEST_SKU: usize = 64;

/// The longest title, handle, option name or value the tables take.
const LONGEST_NAME: usize = 255;

/// The most options a product can have: a variant's signature, its value ids joined by commas,
/// fits the table with 12.
const MOST_OPTIONS: usize = 12;

impl Product {
    /// Start a product titled `title`. Give it a price, then its options in order; `save()` or
    /// awaiting it writes the product and a variant for each mix of the options' values.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let shirt = Product::make("T-shirt")
    ///     .price(Money::of("19.00", "USD")?)
    ///     .option("Size", ["S", "M", "L"])
    ///     .option("Colour", ["Red", "Blue"])
    ///     .sku("TS")
    ///     .stock(10)
    ///     .active()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn make(title: impl Into<String>) -> PendingProduct {
        PendingProduct {
            title: title.into(),
            handle: None,
            description: None,
            price: None,
            compare_at: None,
            options: Vec::new(),
            sku: None,
            weight_grams: None,
            dimensions_mm: None,
            stock: 0,
            tracked: true,
            allow_backorder: false,
            low_stock_at: None,
            status: ProductStatus::Draft,
        }
    }

    /// The product with `handle` in the current organization.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// if let Some(shirt) = laravel_inventory::Product::find_by_handle("t-shirt").await? {
    ///     println!("{}", shirt.title);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn find_by_handle(handle: &str) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::organization_id.eq(current_organization()) & Self::handle.eq(handle))
            .first()
            .await
    }

    /// The products on sale in the current organization, to filter, order and page further.
    ///
    /// ```no_run
    /// use laravel_inventory::Product;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let newest = Product::active().latest(Product::created_at).get().await?;
    /// # Ok(()) }
    /// ```
    pub fn active() -> db::Builder<Self> {
        Self::query().filter(
            Self::organization_id.eq(current_organization())
                & Self::status.eq(ProductStatus::Active),
        )
    }

    /// Put it on sale, with its `Draft` variants: an `Archived` variant stays off sale.
    ///
    /// ```no_run
    /// # async fn example(mut shirt: laravel_inventory::Product) -> laravel::Result<()> {
    /// shirt.activate().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::NotInOrganization`] when an organization is current and the product is another's,
    /// and the database's when it can't be written.
    pub async fn activate(&mut self) -> laravel::Result<()> {
        organization::check(self.organization_id, self.id)?;
        // The variants first: they aren't on sale until the product is, so a failure between the
        // two puts nothing on sale.
        Variant::query()
            .filter(Variant::product_id.eq(self.id) & Variant::status.eq(ProductStatus::Draft))
            .update()
            .status(ProductStatus::Active)
            .await?;
        self.update().status(ProductStatus::Active).await
    }

    /// Take it off sale for good, keeping its variants and their history.
    ///
    /// ```no_run
    /// # async fn example(mut shirt: laravel_inventory::Product) -> laravel::Result<()> {
    /// shirt.archive().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`activate`](Self::activate).
    pub async fn archive(&mut self) -> laravel::Result<()> {
        organization::check(self.organization_id, self.id)?;
        self.update().status(ProductStatus::Archived).await
    }

    /// Take it off sale while it's being written, to [`activate`](Self::activate) later.
    ///
    /// ```no_run
    /// # async fn example(mut shirt: laravel_inventory::Product) -> laravel::Result<()> {
    /// shirt.draft().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`activate`](Self::activate).
    pub async fn draft(&mut self) -> laravel::Result<()> {
        organization::check(self.organization_id, self.id)?;
        self.update().status(ProductStatus::Draft).await
    }

    /// The variant with `values`, one for each option in the options' order, or `None` when
    /// there are too few or too many, or one isn't among its option's values. A product with no
    /// options has one variant, found with no values.
    ///
    /// ```no_run
    /// # async fn example(shirt: laravel_inventory::Product) -> laravel::Result<()> {
    /// if let Some(small_red) = shirt.variant(["S", "Red"]).await? {
    ///     println!("{}", small_red.title);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn variant<'a>(
        &self,
        values: impl IntoIterator<Item = &'a str>,
    ) -> laravel::Result<Option<Variant>> {
        let options = options(self.id).await?;
        let values: Vec<&str> = values.into_iter().collect();
        if values.len() != options.len() {
            return Ok(None);
        }
        let mut ids = Vec::with_capacity(values.len());
        for ((_, known), value) in options.iter().zip(values) {
            match known.iter().find(|known| known.value == value) {
                Some(known) => ids.push(known.id),
                None => return Ok(None),
            }
        }
        Variant::query()
            .filter(Variant::product_id.eq(self.id) & Variant::signature.eq(signature(ids)))
            .first()
            .await
    }

    /// Add `value` to the end of the option named `option`, and make the variants it mixes into,
    /// priced, sized and statused as the product's first variant, with its stock settings and
    /// none on hand. Their SKUs follow the first variant's when it was made with a
    /// [`sku`](PendingProduct::sku) prefix, and are `None` otherwise. Returns the new variants.
    ///
    /// ```no_run
    /// # async fn example(shirt: laravel_inventory::Product) -> laravel::Result<()> {
    /// let extra_large = shirt.add_value("Size", "XL").await?;
    /// println!("{} new variants", extra_large.len());
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the product has no option named `option`, the option has the
    /// value already, or the value is over 255 characters or makes a variant title or SKU
    /// longer than the table takes; [`Error::TooManyVariants`] when it would make more than
    /// 2048; [`Error::SkuTaken`] when another variant has a new variant's SKU;
    /// [`Error::NotInOrganization`] when an organization is current and the product is
    /// another's.
    pub async fn add_value(
        &self,
        option: &str,
        value: impl Into<String>,
    ) -> laravel::Result<Vec<Variant>> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(Error::invalid(
                "A value can't be blank.",
                format!("Give {option} a value that isn't blank."),
            )
            .into());
        }
        fits("The value", &value)?;
        organization::check(self.organization_id, self.id)?;
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            // Lock the product first, so two servers adding values at once each see the other's
            // and make every mix.
            db::table("inventory_products")
                .filter(col("id").eq(self.id))
                .update(values! { updated_at: clock::now()? })
                .await?;
            let mut options = options(self.id).await?;
            let Some(index) = options.iter().position(|(known, _)| known.name == option) else {
                let names: Vec<&str> = options
                    .iter()
                    .map(|(known, _)| known.name.as_str())
                    .collect();
                return Err(Error::invalid(
                    format!("There's no option named {option}."),
                    format!(
                        "{} has no option named {option}; its options are: {}.",
                        self.title,
                        names.join(", ")
                    ),
                )
                .into());
            };
            if options[index]
                .1
                .iter()
                .any(|known| same(&known.value, &value))
            {
                return Err(Error::invalid(
                    format!("{option} has the value {value} already."),
                    format!(
                        "{option} has the value {value} already: \
                         find its variants with product.variant(..)."
                    ),
                )
                .into());
            }
            at_most(
                options
                    .iter()
                    .enumerate()
                    .map(|(i, (_, values))| values.len() + usize::from(i == index)),
            )?;

            let in_order = latest(Variant::query().filter(Variant::product_id.eq(self.id)))?;
            let (Some(first), Some(last)) = (
                in_order.clone().oldest(Variant::position).first().await?,
                in_order.latest(Variant::position).first().await?,
            ) else {
                return Err(laravel::Error::msg(format!(
                    "{} has no variants",
                    self.title
                )));
            };
            let stock = latest(
                StockLevel::query()
                    .filter(StockLevel::variant_id.eq(first.id) & StockLevel::location_id.eq(0)),
            )?
            .first()
            .await?;
            let prefix = prefix(&first, &options);
            let added = OptionValue::create()
                .option_id(options[index].0.id)
                .value(value.clone())
                .position(options[index].1.len() as i64)
                .await?;
            options[index].1 = vec![added];
            let values: Vec<Vec<OptionValue>> =
                options.into_iter().map(|(_, values)| values).collect();

            let shape = Shape {
                price: first.price.clone(),
                compare_at: first.compare_at.clone(),
                weight_grams: first.weight_grams,
                dimensions_mm: (first.length_mm, first.width_mm, first.height_mm),
                status: first.status,
                stock: 0,
                tracked: stock.as_ref().is_none_or(|level| level.tracked),
                allow_backorder: stock.as_ref().is_some_and(|level| level.allow_backorder),
                low_stock_at: stock.and_then(|level| level.low_stock_at),
            };
            write(
                self,
                mixes(&values),
                last.position + 1,
                prefix.as_deref(),
                &shape,
            )
            .await
        })
        .await
    }
}

impl Variant {
    /// The variant with `sku` in the current organization.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// if let Some(mug) = laravel_inventory::Variant::find_by_sku("MUG").await? {
    ///     println!("{} at {}", mug.title, mug.price.base());
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    pub async fn find_by_sku(sku: &str) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::organization_id.eq(current_organization()) & Self::sku.eq(sku))
            .first()
            .await
    }
}

/// A product being made: [`Product::make`] starts one, and `save()` or awaiting it writes it.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example() -> laravel::Result<()> {
/// let mug = Product::make("Mug").price(Money::of("9.00", "USD")?).sku("MUG").stock(40).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
#[must_use = "a product is written when it's saved or awaited"]
pub struct PendingProduct {
    title: String,
    handle: Option<String>,
    description: Option<String>,
    price: Option<Prices>,
    compare_at: Option<Prices>,
    options: Vec<(String, Vec<String>)>,
    sku: Option<String>,
    weight_grams: Option<i64>,
    dimensions_mm: Option<(i64, i64, i64)>,
    stock: i64,
    tracked: bool,
    allow_backorder: bool,
    low_stock_at: Option<i64>,
    status: ProductStatus,
}

impl PendingProduct {
    /// Its name in URLs, unique in the organization. The default is the title's slug, such as
    /// `t-shirt`, or the first of `t-shirt-2`, `t-shirt-3`.. that's free when another product
    /// has it. A handle given here that another product has is refused with
    /// [`Error::HandleTaken`].
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("T-shirt").handle("classic-tee").price(price);
    /// # }
    /// ```
    pub fn handle(mut self, handle: impl Into<String>) -> Self {
        self.handle = Some(handle.into());
        self
    }

    /// What the product is.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").description("Holds 350 ml.").price(price);
    /// # }
    /// ```
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Every variant's price, until one is changed. This or [`prices`](Self::prices) is required.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example() -> laravel::Result<()> {
    /// let pending = Product::make("Mug").price(Money::of("9.00", "USD")?);
    /// # Ok(()) }
    /// ```
    pub fn price(self, price: Money) -> Self {
        self.prices(Prices::new(price))
    }

    /// Every variant's price list, with a price in each currency it sells in.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example() -> laravel::Result<()> {
    /// let prices = Prices::new(Money::of("9.00", "USD")?).set(Money::of("8.50", "EUR")?);
    /// let pending = Product::make("Mug").prices(prices);
    /// # Ok(()) }
    /// ```
    pub fn prices(mut self, prices: Prices) -> Self {
        self.price = Some(prices);
        self
    }

    /// The "was" price, shown struck through beside the price.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example() -> laravel::Result<()> {
    /// let pending = Product::make("Mug")
    ///     .price(Money::of("9.00", "USD")?)
    ///     .compare_at(Money::of("12.00", "USD")?);
    /// # Ok(()) }
    /// ```
    pub fn compare_at(mut self, price: Money) -> Self {
        self.compare_at = Some(Prices::new(price));
        self
    }

    /// A way the product varies, such as Size, with its values in order. Each mix of one value
    /// from every option is a variant, up to 2048.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("T-shirt")
    ///     .price(price)
    ///     .option("Size", ["S", "M", "L"])
    ///     .option("Colour", ["Red", "Blue"]);
    /// # }
    /// ```
    pub fn option(
        mut self,
        name: impl Into<String>,
        values: impl IntoIterator<Item: Into<String>>,
    ) -> Self {
        self.options
            .push((name.into(), values.into_iter().map(Into::into).collect()));
        self
    }

    /// The start of every variant's SKU: `TS` makes `TS-S-RED` for the variant S / Red, and a
    /// product with no options gets the prefix itself. Without one, SKUs are `None`.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).sku("MUG");
    /// # }
    /// ```
    pub fn sku(mut self, prefix: impl Into<String>) -> Self {
        self.sku = Some(prefix.into());
        self
    }

    /// Every variant's weight, in grams.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).weight_grams(320);
    /// # }
    /// ```
    pub fn weight_grams(mut self, grams: i64) -> Self {
        self.weight_grams = Some(grams);
        self
    }

    /// Every variant's size, in millimetres.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).dimensions_mm(120, 85, 95);
    /// # }
    /// ```
    pub fn dimensions_mm(mut self, length: i64, width: i64, height: i64) -> Self {
        self.dimensions_mm = Some((length, width, height));
        self
    }

    /// How many of each variant are on hand, logged as a restock.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).stock(40);
    /// # }
    /// ```
    pub fn stock(mut self, on_hand: i64) -> Self {
        self.stock = on_hand;
        self
    }

    /// Whether holds and sales are limited by the stock. The default is `true`; `false` sells
    /// any number, as a download or a service does.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Gift wrap").price(price).tracked(false);
    /// # }
    /// ```
    pub fn tracked(mut self, tracked: bool) -> Self {
        self.tracked = tracked;
        self
    }

    /// Whether holds may take more than is on hand, to fill when a restock comes. The default
    /// is `false`.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).allow_backorder(true);
    /// # }
    /// ```
    pub fn allow_backorder(mut self, allow: bool) -> Self {
        self.allow_backorder = allow;
        self
    }

    /// Record `LowStock` when a variant's available falls to `available` or below.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).stock(40).low_stock_at(5);
    /// # }
    /// ```
    pub fn low_stock_at(mut self, available: i64) -> Self {
        self.low_stock_at = Some(available);
        self
    }

    /// Put the product and its variants on sale now. The default is `Draft`.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # fn example(price: Money) {
    /// let pending = Product::make("Mug").price(price).active();
    /// # }
    /// ```
    pub fn active(mut self) -> Self {
        self.status = ProductStatus::Active;
        self
    }

    /// Write the product, its options, their values and its variants, with each variant's stock
    /// row, in one transaction. Awaiting the builder does the same.
    ///
    /// ```no_run
    /// # use laravel_inventory::prelude::*;
    /// # async fn example(price: Money) -> laravel::Result<()> {
    /// let mug = Product::make("Mug").price(price).save().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when it has no price, a price, weight or dimension is below 0, an
    /// option has no values or repeats one, two options share a name, it has more than 12
    /// options, the stock or `low_stock_at` is below 0 or over 1,000,000,000, or a title,
    /// handle, option name or value is over 255 characters, or a SKU over 64;
    /// [`Error::TooManyVariants`] when the options make more than 2048 variants;
    /// [`Error::HandleTaken`] and [`Error::SkuTaken`] when another product in the organization
    /// has the handle given with [`handle`](Self::handle), or another variant a SKU. Nothing is
    /// written when it fails.
    pub async fn save(self) -> laravel::Result<Product> {
        let Some(price) = self.price.clone() else {
            return Err(Error::invalid(
                "A product needs a price.",
                format!(
                    "{} needs a price: give it .price(money) or .prices(prices).",
                    self.title
                ),
            )
            .into());
        };
        self.check()?;
        let handle = self.handle.clone().unwrap_or_else(|| self.title.slug());
        if handle.is_empty() {
            return Err(Error::invalid(
                "A product needs a handle.",
                format!(
                    "The title {:?} makes no handle: give the product a .handle(..).",
                    self.title
                ),
            )
            .into());
        }
        fits("The handle", &handle)?;
        let organization = current_organization();
        if self.handle.is_some()
            && Product::query()
                .filter(
                    Product::organization_id.eq(organization) & Product::handle.eq(handle.as_str()),
                )
                .exists()
                .await?
        {
            return Err(Error::HandleTaken { handle }.into());
        }
        if let Some(prefix) = &self.sku {
            let names: Vec<Vec<&str>> = self
                .options
                .iter()
                .map(|(_, values)| values.iter().map(String::as_str).collect())
                .collect();
            let skus: Vec<String> = mixes(&names)
                .into_iter()
                .map(|mix| sku(prefix, mix.into_iter().copied()))
                .collect();
            let taken = Variant::query()
                .filter(Variant::organization_id.eq(organization) & Variant::sku.is_in(skus))
                .first()
                .await?;
            if let Some(sku) = taken.and_then(|variant| variant.sku) {
                return Err(Error::SkuTaken { sku }.into());
            }
        }

        let shape = Shape {
            price,
            compare_at: self.compare_at.clone().map(Json),
            weight_grams: self.weight_grams,
            dimensions_mm: self
                .dimensions_mm
                .map_or((None, None, None), |(l, w, h)| (Some(l), Some(w), Some(h))),
            status: self.status,
            stock: self.stock,
            tracked: self.tracked,
            allow_backorder: self.allow_backorder,
            low_stock_at: self.low_stock_at,
        };
        let mut attempts = 0;
        loop {
            let handle = match self.handle {
                Some(_) => handle.clone(),
                None => free_handle(organization, &handle).await?,
            };
            fits("The handle", &handle)?;
            match self.insert(&handle, &shape).await {
                Err(error)
                    if self.handle.is_none()
                        && attempts < HANDLE_ATTEMPTS
                        && matches!(
                            Error::from_laravel(&error),
                            Some(Error::HandleTaken { .. })
                        ) =>
                {
                    attempts += 1;
                }
                written => return written,
            }
        }
    }

    /// Write the product with `handle`, its options and its variants, in one transaction.
    async fn insert(&self, handle: &str, shape: &Shape) -> laravel::Result<Product> {
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            let product = Product::create()
                .handle(handle)
                .title(self.title.clone())
                .description(self.description.clone())
                .status(self.status)
                .await
                .map_err(|error| {
                    if db::is_unique_violation(&error) {
                        Error::HandleTaken {
                            handle: handle.to_owned(),
                        }
                        .into()
                    } else {
                        error
                    }
                })?;
            let mut values = Vec::with_capacity(self.options.len());
            for (position, (name, names)) in self.options.iter().enumerate() {
                let option = ProductOption::create()
                    .product_id(product.id)
                    .name(name.clone())
                    .position(position as i64)
                    .await?;
                let mut made = Vec::with_capacity(names.len());
                for (position, value) in names.iter().enumerate() {
                    made.push(
                        OptionValue::create()
                            .option_id(option.id)
                            .value(value.clone())
                            .position(position as i64)
                            .await?,
                    );
                }
                values.push(made);
            }
            write(&product, mixes(&values), 0, self.sku.as_deref(), shape).await?;
            Ok(product)
        })
        .await
    }

    /// Refuse what can't be written, before anything is.
    fn check(&self) -> laravel::Result<()> {
        fits("The title", &self.title)?;
        if self.stock < 0 {
            return Err(Error::invalid(
                "Stock can't be below 0.",
                format!(
                    "Stock can't be below 0, and {} is: give .stock(..) 0 or more.",
                    self.stock
                ),
            )
            .into());
        }
        stock::at_most("The stock", self.stock)?;
        if let Some(available) = self.low_stock_at.filter(|available| *available < 0) {
            return Err(Error::invalid(
                "A low-stock threshold can't be below 0.",
                format!("low_stock_at can't be below 0, and {available} is: give it 0 or more."),
            )
            .into());
        }
        if let Some(available) = self.low_stock_at {
            stock::at_most("A low-stock threshold", available)?;
        }
        let prices = self.price.iter().chain(&self.compare_at);
        if let Some(price) = prices
            .flat_map(Prices::all)
            .find(|price| price.is_negative())
        {
            return Err(Error::invalid(
                "A price can't be below 0.",
                format!(
                    "A price can't be below 0, and {price} is: give .price(..) and .compare_at(..) 0 or more."
                ),
            )
            .into());
        }
        let (length, width, height) = self.dimensions_mm.unwrap_or_default();
        if self
            .weight_grams
            .unwrap_or_default()
            .min(length)
            .min(width)
            .min(height)
            < 0
        {
            return Err(Error::invalid(
                "A weight or dimension can't be below 0.",
                "A weight or dimension can't be below 0: give .weight_grams(..) and .dimensions_mm(..) 0 or more.",
            )
            .into());
        }
        if self.options.len() > MOST_OPTIONS {
            return Err(Error::invalid(
                format!("A product can have at most {MOST_OPTIONS} options."),
                format!(
                    "A product can have at most {MOST_OPTIONS} options, and this has {}: give it fewer.",
                    self.options.len()
                ),
            )
            .into());
        }
        for (i, (name, values)) in self.options.iter().enumerate() {
            if name.trim().is_empty() {
                return Err(Error::invalid(
                    "An option's name can't be blank.",
                    "Give each option a name that isn't blank.",
                )
                .into());
            }
            fits("An option's name", name)?;
            if self.options[..i]
                .iter()
                .any(|(earlier, _)| same(earlier, name))
            {
                return Err(Error::invalid(
                    format!("Two options are named {name}."),
                    format!(
                        "Two options are named {name}: give each option one name, with all its values."
                    ),
                )
                .into());
            }
            if values.is_empty() {
                return Err(Error::invalid(
                    format!("{name} needs a value."),
                    format!("The option {name} has no values: give it at least one."),
                )
                .into());
            }
            for (j, value) in values.iter().enumerate() {
                if value.trim().is_empty() {
                    return Err(Error::invalid(
                        "A value can't be blank.",
                        format!("Give {name} values that aren't blank."),
                    )
                    .into());
                }
                fits("A value", value)?;
                if values[..j].iter().any(|earlier| same(earlier, value)) {
                    return Err(Error::invalid(
                        format!("{name} has the value {value} twice."),
                        format!("{name} has the value {value} twice: give each value once."),
                    )
                    .into());
                }
            }
        }
        at_most(self.options.iter().map(|(_, values)| values.len()))
    }
}

impl IntoFuture for PendingProduct {
    type Output = laravel::Result<Product>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.save())
    }
}

/// What every new variant of a product is made with.
struct Shape {
    price: Prices,
    compare_at: Option<Json<Prices>>,
    weight_grams: Option<i64>,
    dimensions_mm: (Option<i64>, Option<i64>, Option<i64>),
    status: ProductStatus,
    stock: i64,
    tracked: bool,
    allow_backorder: bool,
    low_stock_at: Option<i64>,
}

/// Write a variant of `product` for each mix, numbered from `position`, with its values, its
/// stock row and its opening stock, in the caller's transaction.
async fn write(
    product: &Product,
    mixes: Vec<Vec<&OptionValue>>,
    position: i64,
    prefix: Option<&str>,
    shape: &Shape,
) -> laravel::Result<Vec<Variant>> {
    let (length_mm, width_mm, height_mm) = shape.dimensions_mm;
    let mut variants = Vec::with_capacity(mixes.len());
    for (offset, mix) in (0..).zip(mixes) {
        let names: Vec<&str> = mix.iter().map(|value| value.value.as_str()).collect();
        let sku = prefix.map(|prefix| sku(prefix, names.iter().copied()));
        if let Some(long) = sku.as_ref().filter(|sku| sku.chars().count() > LONGEST_SKU) {
            return Err(Error::invalid(
                format!("A SKU can have at most {LONGEST_SKU} characters."),
                format!(
                    "The SKU {long} is longer than {LONGEST_SKU} characters: \
                     give the product a shorter .sku(..)."
                ),
            )
            .into());
        }
        let title = if names.is_empty() {
            product.title.clone()
        } else {
            names.join(" / ")
        };
        fits("The variant title, its values joined by \" / \",", &title)?;
        let variant = Variant::create()
            .organization_id(product.organization_id)
            .product_id(product.id)
            .sku(sku.clone())
            .title(title)
            .signature(signature(mix.iter().map(|value| value.id)))
            .position(position + offset)
            .price(shape.price.clone())
            .compare_at(shape.compare_at.clone())
            .weight_grams(shape.weight_grams)
            .length_mm(length_mm)
            .width_mm(width_mm)
            .height_mm(height_mm)
            .status(shape.status)
            .await
            .map_err(|error| match sku {
                Some(sku) if db::is_unique_violation(&error) => Error::SkuTaken { sku }.into(),
                _ => error,
            })?;
        if !mix.is_empty() {
            db::table("inventory_variant_values")
                .insert(
                    mix.iter()
                        .map(|value| values! { variant_id: variant.id, value_id: value.id })
                        .collect::<Vec<_>>(),
                )
                .await?;
        }

        let level = change::prepare(variant.id).await?;
        db::table("inventory_stock_levels")
            .filter(col("id").eq(level))
            .update(values! {
                tracked: shape.tracked,
                allow_backorder: shape.allow_backorder,
                low_stock_at: shape.low_stock_at,
            })
            .await?;
        if shape.stock > 0 {
            let restock = Change::new(MovementReason::Restock, shape.stock, 0);
            let Outcome::Moved(movement) = change::apply(level, restock).await? else {
                return Err(laravel::Error::msg(format!(
                    "variant {} refused its opening stock",
                    variant.id
                )));
            };
            outbox::record(&StockAdjusted {
                id: outbox::id(),
                movement_id: movement.id,
                variant_id: variant.id,
                reason: MovementReason::Restock,
                change: shape.stock,
                on_hand: movement.on_hand_after,
            })
            .await?;
        }
        variants.push(variant);
    }
    Ok(variants)
}

/// A product's options in order, each with its values in order.
async fn options(product: i64) -> laravel::Result<Vec<(ProductOption, Vec<OptionValue>)>> {
    let options = latest(ProductOption::query().filter(ProductOption::product_id.eq(product)))?
        .oldest(ProductOption::position)
        .get()
        .await?;
    let mut grouped: Vec<_> = options
        .into_iter()
        .map(|option| (option, Vec::new()))
        .collect();
    if grouped.is_empty() {
        return Ok(grouped);
    }
    let ids: Vec<i64> = grouped.iter().map(|(option, _)| option.id).collect();
    let values = latest(OptionValue::query().filter(OptionValue::option_id.is_in(ids)))?
        .oldest(OptionValue::position)
        .get()
        .await?;
    for value in values {
        if let Some((_, list)) = grouped
            .iter_mut()
            .find(|(option, _)| option.id == value.option_id)
        {
            list.push(value);
        }
    }
    Ok(grouped)
}

/// Each mix of one value from every option, the first option varying slowest. No options make
/// one empty mix.
fn mixes<T>(options: &[Vec<T>]) -> Vec<Vec<&T>> {
    options.iter().fold(vec![Vec::new()], |mixes, values| {
        mixes
            .iter()
            .flat_map(|mix| {
                values.iter().map(|value| {
                    let mut mix = mix.clone();
                    mix.push(value);
                    mix
                })
            })
            .collect()
    })
}

/// The SKU `prefix` makes for a variant with `values`: `TS-S-RED`, or the prefix alone.
fn sku<'a>(prefix: &str, values: impl IntoIterator<Item = &'a str>) -> String {
    values.into_iter().fold(prefix.to_owned(), |sku, value| {
        format!("{sku}-{}", value.slug_with("-").to_uppercase())
    })
}

/// The prefix `variant`'s SKU was made with, when it was made by [`sku`] from its values.
fn prefix(variant: &Variant, options: &[(ProductOption, Vec<OptionValue>)]) -> Option<String> {
    let made = variant.sku.as_deref()?;
    let ids: Vec<&str> = variant.signature.split(',').collect();
    let mut names = Vec::with_capacity(options.len());
    for (_, values) in options {
        let value = values
            .iter()
            .find(|value| ids.contains(&value.id.to_string().as_str()))?;
        names.push(value.value.as_str());
    }
    made.strip_suffix(sku("", names).as_str())
        .map(str::to_owned)
}

/// Refuse options with `counts` values each when they make more variants than a product can have.
fn at_most(counts: impl IntoIterator<Item = usize>) -> laravel::Result<()> {
    let variants = counts
        .into_iter()
        .fold(1u64, |n, count| n.saturating_mul(count as u64));
    if variants > MOST_VARIANTS {
        return Err(Error::TooManyVariants {
            variants,
            most: MOST_VARIANTS,
        }
        .into());
    }
    Ok(())
}

/// `slug`, or the first of `slug-2`, `slug-3`.. that no product in `organization` has.
async fn free_handle(organization: i64, slug: &str) -> laravel::Result<String> {
    // Lowercased, as MySQL's unique index ignores case.
    let taken: HashSet<String> = latest(
        Product::query()
            .filter(Product::organization_id.eq(organization) & Product::handle.starts_with(slug))
            .use_write_connection(),
    )?
    .pluck(Product::handle)
    .await?
    .into_iter()
    .map(|handle: String| handle.to_lowercase())
    .collect();
    let (mut handle, mut n) = (slug.to_owned(), 1);
    while taken.contains(&handle) {
        n += 1;
        handle = format!("{slug}-{n}");
    }
    Ok(handle)
}

/// Refuse `name`, which `what` names, when it's longer than the tables take.
fn fits(what: &str, name: &str) -> laravel::Result<()> {
    if name.chars().count() > LONGEST_NAME {
        return Err(Error::invalid(
            format!("{what} can have at most {LONGEST_NAME} characters."),
            format!("{what} is longer than {LONGEST_NAME} characters: give a shorter one."),
        )
        .into());
    }
    Ok(())
}

/// The variant's value ids in ascending order, joined by commas: unique for each product.
fn signature(ids: impl IntoIterator<Item = i64>) -> String {
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether two option names or values are the same to a shopper, whatever their case.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_vary_the_first_option_slowest() {
        let options = [vec!["S", "M"], vec!["Red", "Blue"]];
        let mixes: Vec<Vec<&str>> = mixes(&options)
            .into_iter()
            .map(|mix| mix.into_iter().copied().collect())
            .collect();
        assert_eq!(
            mixes,
            [["S", "Red"], ["S", "Blue"], ["M", "Red"], ["M", "Blue"]]
        );
        assert_eq!(super::mixes::<&str>(&[]), [Vec::<&&str>::new()]);
    }

    #[test]
    fn skus_join_the_prefix_and_the_values_slugs() {
        assert_eq!(sku("TS", ["S", "Navy blue"]), "TS-S-NAVY-BLUE");
        assert_eq!(sku("MUG", []), "MUG");
    }

    #[test]
    fn signatures_sort_the_value_ids() {
        assert_eq!(signature([12, 3, 7]), "3,7,12");
        assert_eq!(signature([]), "");
    }
}
