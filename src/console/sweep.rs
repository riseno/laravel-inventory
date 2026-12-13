//! Step 2: `inventory:sweep`, which expires the holds whose time is up through
//! `Inventory::sweep()`, scheduled every minute on every server: it's safe on all of them at once.

use laravel::container::Registrar;

/// Register the command and its schedule, once step 2 writes them.
pub(crate) const fn register(_app: &mut Registrar) {}
