use laravel::config::Section;
use laravel::time::ExactDuration;

use crate::Error;

/// The longest a hold lasts, in seconds: 30 days.
pub(crate) const LONGEST_HOLD: i64 = 30 * 24 * 60 * 60;

/// The package's settings, read from the environment when the application starts:
///
/// | Variable | Default | What it sets |
/// | --- | --- | --- |
/// | `INVENTORY_HOLD_MINUTES` | `15` | How long a hold lasts when it doesn't say, from 1 minute to 30 days |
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
        if self.hold_for.as_secs() > LONGEST_HOLD.unsigned_abs() {
            return Err(Error::config(
                "INVENTORY_HOLD_MINUTES",
                "is over 30 days, the longest a hold can keep stock: give 43200 minutes or fewer, such as 15",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::ToSpan;

    use super::*;

    #[test]
    fn a_hold_lasts_from_a_minute_to_30_days() {
        let check = |minutes: i64| {
            InventoryConfig {
                hold_for: minutes.minutes().into(),
            }
            .check()
        };
        assert!(check(0).is_err());
        assert!(check(1).is_ok());
        assert!(check(30 * 24 * 60).is_ok());
        assert!(
            check(30 * 24 * 60 + 1)
                .unwrap_err()
                .to_string()
                .contains("30 days")
        );
    }
}
