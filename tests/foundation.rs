//! The catalogue's models, the stock row's guards, the append-only log, holds' owners, and the
//! inbox, on a migrated database.

mod common;

use common::{Cart, cart, cluster, error, variant};
use laravel::db::{self, Json, col, values};
use laravel::time::Timestamp;
use laravel_inventory::Inbox;
use laravel_inventory::prelude::*;

#[tokio::test]
async fn models_read_back_the_tables_defaults() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let product = variant.product().first().await.unwrap().unwrap();
            assert_eq!(product.status, ProductStatus::Draft);
            assert_eq!(product.organization_id, 0);
            assert_eq!(product.description, None);

            assert_eq!(variant.status, ProductStatus::Draft);
            assert_eq!(variant.sku, None);
            assert_eq!(variant.signature, "");
            assert_eq!(variant.price.base(), Money::of("19.00", "USD").unwrap());
            assert_eq!(variant.compare_at, None);
            let variants = product.variants().get().await.unwrap();
            assert_eq!(
                variants.iter().map(|v| v.id).collect::<Vec<_>>(),
                [variant.id]
            );

            let level = StockLevel::create().variant_id(variant.id).await.unwrap();
            assert_eq!((level.location_id, level.on_hand, level.held), (0, 0, 0));
            assert!(level.tracked && !level.allow_backorder);
        })
        .await;
}

#[tokio::test]
async fn options_values_and_variants_relate() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let size = ProductOption::create()
                .product_id(variant.product_id)
                .name("Size")
                .await
                .unwrap();
            let small = OptionValue::create()
                .option_id(size.id)
                .value("S")
                .await
                .unwrap();
            OptionValue::create()
                .option_id(size.id)
                .value("M")
                .position(1)
                .await
                .unwrap();
            db::table("inventory_variant_values")
                .insert(values! { variant_id: variant.id, value_id: small.id })
                .await
                .unwrap();

            let product = variant.product().first().await.unwrap().unwrap();
            let options = product.options().get().await.unwrap();
            assert_eq!(options.iter().map(|o| o.id).collect::<Vec<_>>(), [size.id]);
            let values: Vec<String> = size
                .values()
                .order_by(OptionValue::position)
                .get()
                .await
                .unwrap()
                .into_iter()
                .map(|value| value.value)
                .collect();
            assert_eq!(values, ["S", "M"]);
            let values = variant.values().get().await.unwrap();
            assert_eq!(values.iter().map(|v| v.id).collect::<Vec<_>>(), [small.id]);

            let refused = OptionValue::create().option_id(size.id).value("S").await;
            assert!(refused.is_err(), "an option has each value once");
        })
        .await;
}

#[tokio::test]
async fn handles_and_skus_are_unique_but_many_variants_have_none() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mut first = variant().await;
            let mut second = variant().await;
            assert_eq!((&first.sku, &second.sku), (&None, &None));

            first.update().sku(Some("TS-S")).await.unwrap();
            let taken = second.update().sku(Some("TS-S")).await;
            assert!(taken.is_err(), "an organization has each SKU once");

            let product = first.product().first().await.unwrap().unwrap();
            let taken = Product::create()
                .handle(product.handle)
                .title("Another")
                .await;
            assert!(taken.is_err(), "an organization has each handle once");
        })
        .await;
}

#[tokio::test]
async fn compare_at_and_measurements_round_trip() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let was = Prices::new(Money::of("25.00", "USD").unwrap());
            let mut variant = variant().await;
            variant
                .update()
                .compare_at(Some(Json(was.clone())))
                .weight_grams(Some(180))
                .length_mm(Some(300))
                .status(ProductStatus::Active)
                .await
                .unwrap();
            let read = Variant::find(variant.id).await.unwrap().unwrap();
            assert_eq!(read.compare_at, Some(Json(was)));
            assert_eq!(
                (read.weight_grams, read.length_mm, read.width_mm),
                (Some(180), Some(300), None)
            );
            assert_eq!(read.status, ProductStatus::Active);
        })
        .await;
}

#[tokio::test]
async fn deleting_a_product_takes_its_variants_and_stock() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            StockLevel::create().variant_id(variant.id).await.unwrap();
            variant
                .product()
                .first()
                .await
                .unwrap()
                .unwrap()
                .delete()
                .await
                .unwrap();
            assert_eq!(Variant::query().count().await.unwrap(), 0);
            assert_eq!(StockLevel::query().count().await.unwrap(), 0);
        })
        .await;
}

#[tokio::test]
async fn stock_changes_only_through_the_log() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let made = StockLevel::create()
                .variant_id(variant.id)
                .on_hand(10)
                .await;
            assert!(
                error(&made.unwrap_err())
                    .to_string()
                    .contains("Inventory::restock")
            );

            let mut level = StockLevel::create().variant_id(variant.id).await.unwrap();
            let changed = level.update().on_hand(10).await;
            assert!(
                error(&changed.unwrap_err())
                    .to_string()
                    .contains("Inventory::restock")
            );
            level.update().low_stock_at(Some(3)).await.unwrap();
            assert_eq!(level.low_stock_at, Some(3));

            // The check backs the engine: no more held than on hand, unless backordered.
            let over = db::table("inventory_stock_levels")
                .filter(col("id").eq(level.id))
                .update(values! { held: 1 })
                .await;
            assert!(
                over.is_err(),
                "the check refuses holding more than is on hand"
            );
            let backordered = db::table("inventory_stock_levels")
                .filter(col("id").eq(level.id))
                .update(values! { held: 1, allow_backorder: true })
                .await;
            assert_eq!(backordered.unwrap(), 1);
            let below = db::table("inventory_stock_levels")
                .filter(col("id").eq(level.id))
                .update(values! { held: -1 })
                .await;
            assert!(below.is_err(), "the check refuses a held below 0");
        })
        .await;
}

#[tokio::test]
async fn movements_are_append_only() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let level = StockLevel::create().variant_id(variant.id).await.unwrap();
            let mut movement = Movement::create()
                .stock_level_id(level.id)
                .variant_id(variant.id)
                .reason(MovementReason::Restock)
                .on_hand_change(0)
                .held_change(0)
                .on_hand_after(0)
                .held_after(0)
                .await
                .unwrap();
            let log = variant.movements().get().await.unwrap();
            assert_eq!(log.iter().map(|m| m.id).collect::<Vec<_>>(), [movement.id]);

            let changed = movement.update().note(Some("oops")).await;
            assert!(
                error(&changed.unwrap_err())
                    .to_string()
                    .contains("Inventory::correct")
            );
            let deleted = movement.delete().await;
            assert!(
                error(&deleted.unwrap_err())
                    .to_string()
                    .contains("append-only")
            );
            assert_eq!(Movement::query().count().await.unwrap(), 1);
        })
        .await;
}

#[tokio::test]
async fn a_variant_never_stocked_reads_zero() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            assert_eq!(variant.stock().await.unwrap(), Stock::default());

            StockLevel::create()
                .variant_id(variant.id)
                .tracked(false)
                .await
                .unwrap();
            let stock = variant.stock().await.unwrap();
            assert!(!stock.tracked);
            assert!(
                stock.can_hold(1_000),
                "a variant that isn't tracked never runs out"
            );
        })
        .await;
}

#[tokio::test]
async fn a_variant_is_on_sale_when_it_and_its_product_are_active() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mut variant = variant().await;
            let mut product = variant.product().first().await.unwrap().unwrap();
            assert!(!variant.on_sale().await.unwrap(), "both start as drafts");

            variant
                .update()
                .status(ProductStatus::Active)
                .await
                .unwrap();
            assert!(!variant.on_sale().await.unwrap(), "its product is a draft");
            product
                .update()
                .status(ProductStatus::Active)
                .await
                .unwrap();
            assert!(variant.on_sale().await.unwrap());
            variant
                .update()
                .status(ProductStatus::Archived)
                .await
                .unwrap();
            assert!(!variant.on_sale().await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn holds_know_their_owner() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let variant = variant().await;
            let level = StockLevel::create().variant_id(variant.id).await.unwrap();
            let (mine, theirs) = (cart().await, cart().await);
            let hold = async |owner: &Cart, status: HoldStatus, quantity: i64| {
                let id = db::table("inventory_holds")
                    .insert_get_id(
                        values! {
                            variant_id: variant.id,
                            stock_level_id: level.id,
                            owner_type: "carts",
                            owner_id: i64::try_from(owner.id).unwrap(),
                            quantity: quantity,
                            status: status,
                            expires_at: Timestamp::now(),
                            created_at: Timestamp::now(),
                            updated_at: Timestamp::now(),
                        },
                        "id",
                    )
                    .await?;
                Ok::<_, laravel::Error>(Hold::find(id).await?.unwrap())
            };
            let mut active = hold(&mine, HoldStatus::Active, 1).await.unwrap();
            let released = hold(&mine, HoldStatus::Released, 1).await.unwrap();
            hold(&theirs, HoldStatus::Active, 1).await.unwrap();

            let holds = mine.holds().get().await.unwrap();
            assert_eq!(holds.iter().map(|h| h.id).collect::<Vec<_>>(), [active.id]);
            let owner = active.owner::<Cart>().await.unwrap();
            assert_eq!(owner.map(|cart| cart.id), Some(mine.id));
            assert!(active.counted);

            let refused = hold(&theirs, HoldStatus::Active, 0).await;
            assert!(refused.is_err(), "the check refuses a hold of nothing");

            // Its quantity is in the row's held, so the model makes, changes and deletes none.
            let made = Hold::create()
                .variant_id(variant.id)
                .stock_level_id(level.id)
                .owner_type("carts")
                .owner_id(1)
                .quantity(1)
                .status(HoldStatus::Active)
                .expires_at(Timestamp::now())
                .await;
            assert!(made.unwrap_err().is_invalid());
            let raised = active.update().quantity(50).await;
            assert!(
                error(&raised.unwrap_err())
                    .to_string()
                    .contains("hold again")
            );
            assert!(active.clone().delete().await.unwrap_err().is_invalid());
            assert_eq!(Hold::find(active.id).await.unwrap().unwrap().quantity, 1);
            released.delete().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn the_inbox_runs_work_once_per_consumer() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let runs = std::sync::atomic::AtomicU32::new(0);
            let work = async || {
                runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            };
            assert!(Inbox::once("report", "01JEVENT", work).await.unwrap());
            assert!(!Inbox::once("report", "01JEVENT", work).await.unwrap());
            assert!(Inbox::once("email", "01JEVENT", work).await.unwrap());
            assert_eq!(runs.into_inner(), 2);

            let failed = Inbox::once("audit", "01JEVENT", async || {
                Err(laravel::Error::msg("the audit log is down"))
            })
            .await;
            assert!(failed.is_err());
            assert!(
                Inbox::once("audit", "01JEVENT", async || Ok(()))
                    .await
                    .unwrap(),
                "a failure leaves the event to try again"
            );
        })
        .await;
}

#[tokio::test]
async fn the_inbox_refuses_a_name_its_columns_would_cut() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let ran = std::sync::atomic::AtomicU32::new(0);
            let work = async || {
                ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            };
            let (long_consumer, long_event) = ("c".repeat(129), "e".repeat(27));
            for (consumer, event) in [
                (long_consumer.as_str(), "01JEVENT"),
                ("report", &long_event),
            ] {
                let refused = Inbox::once(consumer, event, work).await.unwrap_err();
                assert!(
                    matches!(error(&refused), Error::Invalid { .. }),
                    "{refused}"
                );
            }
            assert_eq!(ran.load(std::sync::atomic::Ordering::Relaxed), 0);
            assert!(
                Inbox::once(&"c".repeat(128), &"e".repeat(26), work)
                    .await
                    .unwrap()
            );
        })
        .await;
}

#[tokio::test]
async fn refusals_render_as_json_for_a_client_that_expects_it() {
    let refusal: laravel::Error = Error::NotEnoughStock {
        variant_id: 1,
        available: 0,
        requested: 2,
    }
    .into();
    assert!(refusal.is_not_enough_stock());
    assert!(!refusal.is_below_held());
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn products_and_variants_are_made_in_the_current_organization() {
    use laravel::model::create;
    use laravel_organization::Organization;

    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let acme: Organization = serde_json::from_value(serde_json::json!({
                "id": 42, "owner_id": 1, "name": "Acme", "slug": "acme", "personal": false,
                "settings": {}, "deleted_at": null, "suspended_at": null,
                "created_at": "2026-12-13T09:00:00Z", "updated_at": "2026-12-13T09:00:00Z",
            }))
            .unwrap();
            acme.make_current();
            let variant = variant().await;
            assert_eq!(variant.organization_id, 42);
            assert_eq!(
                variant
                    .product()
                    .first()
                    .await
                    .unwrap()
                    .unwrap()
                    .organization_id,
                42
            );

            Organization::forget_current();
            let product = create!(Product {
                handle: "mug",
                title: "Mug"
            })
            .await
            .unwrap();
            assert_eq!(product.organization_id, 0);
        })
        .await;
}
