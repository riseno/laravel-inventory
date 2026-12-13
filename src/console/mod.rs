//! The scheduled command: `inventory:sweep` every minute.

mod sweep;

use laravel::container::Registrar;

/// Register the commands and their schedules.
pub(crate) fn register(app: &mut Registrar) {
    sweep::register(app);
}
