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
    let current = current_organization();
    if current != 0 && organization_id != current {
        return Err(Error::NotInOrganization { product_id });
    }
    Ok(())
}
