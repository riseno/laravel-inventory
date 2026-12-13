use laravel::model::{HasMany, model};
use laravel::time::Timestamp;

/// A way a product varies, such as Size, with its values in order.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(product: Product) -> laravel::Result<()> {
/// for option in product.options().get().await? {
///     let values = option.values().get().await?;
///     println!("{}: {} values", option.name, values.len());
/// }
/// # Ok(()) }
/// ```
#[model(table = "inventory_product_options")]
#[non_exhaustive]
pub struct ProductOption {
    pub id: i64,
    pub product_id: i64,
    /// Such as `Size`: unique in the product.
    pub name: String,
    /// Its place among the product's options, from 0.
    #[default]
    pub position: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[has_many(foreign_key = "option_id")]
    pub values: HasMany<OptionValue>,
}

/// One value of an option, such as `M` of Size.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant) -> laravel::Result<()> {
/// let values: Vec<String> = variant.values().get().await?.into_iter().map(|value| value.value).collect();
/// # Ok(()) }
/// ```
#[model(table = "inventory_option_values")]
#[non_exhaustive]
pub struct OptionValue {
    pub id: i64,
    pub option_id: i64,
    /// Such as `M`: unique in the option.
    pub value: String,
    /// Its place among the option's values, from 0.
    #[default]
    pub position: i64,
}
