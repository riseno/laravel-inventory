//! `inventory:sweep`, which expires the holds whose time is up through `Inventory::sweep()`,
//! scheduled every minute on every server: it's safe on all of them at once.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use crate::Inventory;

/// Expire the holds whose time is up, and give their stock back.
#[derive(clap::Parser)]
#[command(name = "inventory:sweep")]
pub(crate) struct Sweep;

#[laravel::console::command]
impl Sweep {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let expired = Inventory::sweep().await?;
        console.info(format!(
            "Expired {expired} hold{}.",
            if expired == 1 { "" } else { "s" }
        ));
        Ok(())
    }
}

/// Register the command and schedule it every minute.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Sweep>();
    app.schedule().command("inventory:sweep").every_minute();
}
