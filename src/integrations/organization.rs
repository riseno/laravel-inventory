//! The `organization` feature: each laravel-organization `Organization` has a catalogue of its
//! own. Without the feature, everything is organization `0`.

use crate::Error;

/// The current organization's id, or `0` outside one.
#[cfg(feature = "organization")]
pub(crate) fn current_organization() -> i64 {
    laravel_organization::Organization::current().map_or(0, |organization| organization.id)
}

/// `0`: without the `organization` feature there's one catalogue.
#[cfg(not(feature = "organization"))]
pub(crate) const fn current_organization() -> i64 {
    0
}

/// [`Error::NotInOrganization`] when an organization is current and product `product_id`, of
/// `organization_id`, is another's. None is current in a console command or a job that works
/// across them.
pub(crate) fn check(organization_id: i64, product_id: i64) -> Result<(), Error> {
    check_in(current_organization(), organization_id, product_id)
}

/// [`check`], against `expected` instead of the current organization: `0` takes any.
pub(crate) fn check_in(expected: i64, organization_id: i64, product_id: i64) -> Result<(), Error> {
    if expected != 0 && organization_id != expected {
        return Err(Error::NotInOrganization { product_id });
    }
    Ok(())
}

// laravel-rust 0.3's `#[model]` makes `find` and the route binding with no scope, so the scoped
// paths are laravel-organization's: `Variant::scoped().find(id)`, `Scoped<Variant>` and
// `Variant::without_organization_scope()`. Not `#[belongs_to_organization]`: its guard would fail
// this package's own queries, and every guest's.
#[cfg(feature = "organization")]
mod tenant {
    use laravel::db::Builder;
    use laravel_organization::__private::{Level, TenantColumn};
    use laravel_organization::BelongsToTenant;

    use crate::{Product, Variant};

    macro_rules! belongs_to_organization {
        ($($model:ty),*) => {$(
            impl BelongsToTenant for $model {
                const __TENANT: TenantColumn<Self> = TenantColumn {
                    level: Level::Organization,
                    column: Self::organization_id,
                };

                fn __query() -> Builder<Self> {
                    Self::query()
                }
            }
        )*};
    }

    belongs_to_organization!(Product, Variant);
}
