use laravel::model::{Draft, HasMany, Hooks, model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::integrations::organization::current_organization;
use crate::{ProductOption, Variant};

/// Whether a product or a variant is on sale. A variant is on sale when it and its product are
/// both `Active`.
///
/// ```
/// use laravel_inventory::ProductStatus;
///
/// assert_eq!(ProductStatus::default(), ProductStatus::Draft);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProductStatus {
    /// Being written: not on sale yet. What a new product or variant is.
    #[default]
    Draft,
    /// On sale.
    Active,
    /// No longer sold, and kept with its history.
    Archived,
}

/// What a shop sells: a handle, a title, a description and a status, with its options and the
/// variants they make. With the `organization` feature, it belongs to the organization that was
/// current when it was made, and its handle is unique in that organization.
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(product: Product) -> laravel::Result<()> {
/// let variants = product.variants().get().await?;
/// println!("{} has {} variants", product.title, variants.len());
/// # Ok(()) }
/// ```
#[model(table = "inventory_products", hooks)]
#[non_exhaustive]
pub struct Product {
    pub id: i64,
    /// The organization it belongs to, `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    /// Its name in URLs, such as `t-shirt`: unique in the organization.
    pub handle: String,
    pub title: String,
    pub description: Option<String>,
    #[default]
    pub status: ProductStatus,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// The ways it varies, such as Size and Colour.
    #[has_many]
    pub options: HasMany<ProductOption>,
    /// One for each mix of its options' values, or one for a product with no options.
    #[has_many]
    pub variants: HasMany<Variant>,
}

/// A new product belongs to the current organization, unless the create names one.
impl Hooks for Product {
    async fn creating(draft: &mut Draft<Self>) -> laravel::Result<()> {
        if draft.get(Self::organization_id).is_none() {
            draft.set(Self::organization_id, current_organization());
        }
        Ok(())
    }
}
