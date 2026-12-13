use laravel::config::Section;
use laravel::time::ExactDuration;

use crate::Error;

/// The package's settings, read from the environment when the application starts:
///
/// | Variable | Default | What it sets |
/// | --- | --- | --- |
/// | `INVENTORY_HOLD_MINUTES` | `15` | How long a hold lasts when it doesn't say |
///
/// Or set them in code:
///
/// ```no_run
/// use laravel::Application;
/// use laravel::time::ToSpan;
/// use laravel_inventory::InventoryConfig;
///
/// let app = Application::configure().with_config(|config, _| {
///     config.section_mut::<InventoryConfig>().hold_for = 30.minutes().into();
/// });
/// # let _ = app;
/// ```
#[derive(Clone, Debug, Section)]
#[non_exhaustive]
pub struct InventoryConfig {
    /// How long a hold lasts when it doesn't say, read in minutes from `INVENTORY_HOLD_MINUTES`.
    #[env("INVENTORY_HOLD_MINUTES", minutes, default = 15)]
    pub hold_for: ExactDuration,
}

impl InventoryConfig {
    #[allow(dead_code, reason = "step 2's holds read it")]
    pub(crate) fn current() -> Self {
        laravel::config().section::<Self>().clone()
    }

    /// The error that names the setting that's out of range, if any.
    pub(crate) fn check(&self) -> Result<(), Error> {
        if self.hold_for.as_secs() < 60 {
            return Err(Error::config(
                "INVENTORY_HOLD_MINUTES",
                "is under a minute: give a hold at least 1 minute, such as 15",
            ));
        }
        Ok(())
    }
}
