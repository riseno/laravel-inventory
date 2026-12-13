//! The domain events. Each is written to the outbox in the transaction that made the change, then
//! dispatched as a Laravel event, so a `#[listener]` hears it and `#[listener(queued)]` hands it to
//! the queue. Delivery is at least once: deduplicate on `id` with
//! [`Inbox::once`](crate::Inbox::once).

use laravel::event::Event;
use laravel::queue::Queueable;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::MovementReason;

pub(crate) mod outbox;

pub use outbox::{Inbox, Outbox};

/// A domain event's name and id, as the outbox stores it.
pub trait InventoryEvent: Serialize + Send + Sync + 'static {
    /// The name the outbox stores, which is the type's name.
    const NAME: &'static str;

    /// The event's id, a ULID, the same on every delivery.
    fn id(&self) -> &str;
}

macro_rules! events {
    ($($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* pub $field:ident: $ty:ty,)* })*) => {
        $(
            $(#[$meta])*
            #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Event, Queueable)]
            #[non_exhaustive]
            pub struct $name {
                /// The event's id, a ULID, the same on every delivery.
                pub id: String,
                $($(#[$field_meta])* pub $field: $ty,)*
            }

            impl InventoryEvent for $name {
                const NAME: &'static str = stringify!($name);

                fn id(&self) -> &str {
                    &self.id
                }
            }
        )*

        /// Dispatch an outbox row's event by its name.
        pub(crate) async fn dispatch(name: &str, payload: &str) -> laravel::Result<()> {
            match name {
                $(stringify!($name) => laravel::event::dispatch(serde_json::from_str::<$name>(payload)?).await,)*
                other => Err(laravel::Error::msg(format!("the outbox has an event it doesn't know: `{other}`"))),
            }
        }
    };
}

events! {
    /// Stock was kept for an owner by a hold, or a hold's quantity or time changed.
    ///
    /// ```no_run
    /// use laravel_inventory::StockHeld;
    ///
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.listen(async |held: laravel::event::Event<StockHeld>| {
    ///         tracing::info!(hold = held.hold_id, quantity = held.quantity, "Stock held");
    ///     });
    /// });
    /// ```
    StockHeld {
        pub hold_id: i64,
        pub variant_id: i64,
        /// The owner's table, such as `carts`.
        pub owner_type: String,
        pub owner_id: i64,
        /// What the hold keeps now.
        pub quantity: i64,
        pub expires_at: Timestamp,
    }

    /// A hold gave its stock back: released by its owner, or expired.
    ///
    /// ```no_run
    /// use laravel_inventory::StockReleased;
    ///
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.listen(async |released: laravel::event::Event<StockReleased>| {
    ///         tracing::info!(hold = released.hold_id, reason = ?released.reason, "Stock released");
    ///     });
    /// });
    /// ```
    StockReleased {
        pub hold_id: i64,
        pub variant_id: i64,
        pub owner_type: String,
        pub owner_id: i64,
        pub quantity: i64,
        /// [`Release`](crate::MovementReason::Release) or [`Expire`](crate::MovementReason::Expire).
        pub reason: MovementReason,
    }

    /// A hold was sold: what it kept left the shelf.
    ///
    /// ```no_run
    /// use laravel_inventory::StockCommitted;
    ///
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.listen(async |sold: laravel::event::Event<StockCommitted>| {
    ///         tracing::info!(variant = sold.variant_id, quantity = sold.quantity, "Stock sold");
    ///     });
    /// });
    /// ```
    StockCommitted {
        pub hold_id: i64,
        pub variant_id: i64,
        pub owner_type: String,
        pub owner_id: i64,
        pub quantity: i64,
    }

    /// On hand was changed by an adjustment: a restock, a correction, damage or a return.
    ///
    /// ```no_run
    /// use laravel_inventory::StockAdjusted;
    ///
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.listen(async |adjusted: laravel::event::Event<StockAdjusted>| {
    ///         tracing::info!(variant = adjusted.variant_id, on_hand = adjusted.on_hand, "Stock adjusted");
    ///     });
    /// });
    /// ```
    StockAdjusted {
        pub movement_id: i64,
        pub variant_id: i64,
        pub reason: MovementReason,
        /// What on hand changed by, below 0 for damage.
        pub change: i64,
        /// On hand after it.
        pub on_hand: i64,
    }

    /// A variant's available stock fell to its `low_stock_at` or below. It's recorded once each
    /// time it crosses, not again until it rises above and falls back.
    ///
    /// ```no_run
    /// use laravel::event::listener;
    /// use laravel_inventory::{Inbox, LowStock};
    ///
    /// #[listener(queued)]
    /// async fn reorder(low: laravel::event::Event<LowStock>) -> laravel::Result<()> {
    ///     Inbox::once("reorder", &low.id, async || {
    ///         // Email purchasing about low.variant_id...
    ///         Ok(())
    ///     })
    ///     .await?;
    ///     Ok(())
    /// }
    /// ```
    LowStock {
        pub variant_id: i64,
        pub available: i64,
        pub threshold: i64,
    }
}
