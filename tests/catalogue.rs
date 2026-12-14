//! `Product::make(..)` and the variants its options make, and the catalogue's lookups, on a
//! migrated database.

mod common;

use common::{cluster, error};
use laravel::db::{self, col};
use laravel_inventory::prelude::*;

fn usd(amount: &str) -> Money {
    Money::of(amount, "USD").unwrap()
}

async fn shirt() -> Product {
    Product::make("T-shirt")
        .price(usd("19.00"))
        .option("Size", ["S", "M", "L"])
        .option("Colour", ["Red", "Blue"])
        .sku("TS")
        .stock(10)
        .active()
        .await
        .unwrap()
}

async fn variants(product: &Product) -> Vec<Variant> {
    product
        .variants()
        .oldest(Variant::position)
        .get()
        .await
        .unwrap()
}

async fn rows(table: &str) -> u64 {
    db::table(table).count().await.unwrap()
}

async fn stock_adjusted() -> u64 {
    db::table("inventory_outbox")
        .filter(col("name").eq("StockAdjusted"))
        .count()
        .await
        .unwrap()
}

#[tokio::test]
async fn options_make_a_variant_for_each_mix() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let shirt = shirt().await;
            assert_eq!(shirt.handle, "t-shirt");
            assert_eq!(shirt.status, ProductStatus::Active);

            let variants = variants(&shirt).await;
            let titles: Vec<&str> = variants.iter().map(|v| v.title.as_str()).collect();
            assert_eq!(
                titles,
                [
                    "S / Red", "S / Blue", "M / Red", "M / Blue", "L / Red", "L / Blue"
                ]
            );
            let skus: Vec<&str> = variants.iter().filter_map(|v| v.sku.as_deref()).collect();
            assert_eq!(
                skus,
                [
                    "TS-S-RED",
                    "TS-S-BLUE",
                    "TS-M-RED",
                    "TS-M-BLUE",
                    "TS-L-RED",
                    "TS-L-BLUE"
                ]
            );
            for (position, variant) in (0..).zip(&variants) {
                assert_eq!(variant.position, position);
                assert_eq!(variant.status, ProductStatus::Active);
                assert_eq!(variant.price.base(), usd("19.00"));
                let mut ids: Vec<i64> = variant
                    .values()
                    .get()
                    .await
                    .unwrap()
                    .iter()
                    .map(|value| value.id)
                    .collect();
                ids.sort_unstable();
                let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
                assert_eq!(variant.signature, ids.join(","));
            }
        })
        .await;
}

#[tokio::test]
async fn a_product_with_no_options_has_one_variant() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mug = Product::make("Mug")
                .description("Holds 350 ml.")
                .price(usd("9.00"))
                .compare_at(usd("12.00"))
                .sku("MUG")
                .weight_grams(320)
                .dimensions_mm(120, 85, 95)
                .await
                .unwrap();
            assert_eq!(mug.status, ProductStatus::Draft);
            assert_eq!(mug.description.as_deref(), Some("Holds 350 ml."));

            let [variant] = <[Variant; 1]>::try_from(variants(&mug).await).unwrap();
            assert_eq!(variant.title, "Mug");
            assert_eq!(variant.sku.as_deref(), Some("MUG"));
            assert_eq!(variant.signature, "");
            assert_eq!(variant.status, ProductStatus::Draft);
            assert_eq!(variant.compare_at.as_ref().unwrap().0.base(), usd("12.00"));
            assert_eq!(
                (
                    variant.weight_grams,
                    variant.length_mm,
                    variant.width_mm,
                    variant.height_mm
                ),
                (Some(320), Some(120), Some(85), Some(95))
            );
            assert_eq!(variant.stock().await.unwrap().on_hand, 0);
            assert_eq!(variant.movements().count().await.unwrap(), 0);
            assert_eq!(stock_adjusted().await, 0);

            let plain = Product::make("Plate").price(usd("5.00")).await.unwrap();
            assert_eq!(variants(&plain).await[0].sku, None);
        })
        .await;
}

#[tokio::test]
async fn stock_is_a_restock_of_each_variant() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let shirt = Product::make("T-shirt")
                .price(usd("19.00"))
                .option("Size", ["S", "M", "L"])
                .option("Colour", ["Red", "Blue"])
                .stock(10)
                .allow_backorder(true)
                .low_stock_at(3)
                .await
                .unwrap();
            for variant in variants(&shirt).await {
                let stock = variant.stock().await.unwrap();
                assert_eq!((stock.on_hand, stock.held, stock.available), (10, 0, 10));
                assert!(stock.tracked && stock.allow_backorder);
                assert_eq!(stock.low_stock_at, Some(3));
                let [movement] =
                    <[Movement; 1]>::try_from(variant.movements().get().await.unwrap()).unwrap();
                assert_eq!(movement.reason, MovementReason::Restock);
                assert_eq!((movement.on_hand_change, movement.on_hand_after), (10, 10));
            }
            assert_eq!(stock_adjusted().await, 6);

            let gift_wrap = Product::make("Gift wrap")
                .price(usd("2.00"))
                .tracked(false)
                .await
                .unwrap();
            assert!(!variants(&gift_wrap).await[0].stock().await.unwrap().tracked);
        })
        .await;
}

#[tokio::test]
async fn too_many_variants_are_refused_with_nothing_written() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let made = Product::make("Poster")
                .price(usd("15.00"))
                .option("Print", (0..683).map(|n| n.to_string()))
                .option("Size", ["A3", "A2", "A1"])
                .await;
            assert_eq!(
                error(&made.unwrap_err()),
                Error::TooManyVariants {
                    variants: 2049,
                    most: 2048
                }
            );
            for table in [
                "inventory_products",
                "inventory_product_options",
                "inventory_variants",
            ] {
                assert_eq!(rows(table).await, 0, "{table} is empty");
            }
        })
        .await;
}

#[tokio::test]
async fn products_that_cant_be_written_say_what_to_fix() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let refusals = [
                (Product::make("Mug"), ".price(money)"),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .option("Size", Vec::<String>::new()),
                    "has no values",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .option("Size", ["S"])
                        .option("size", ["M"]),
                    "Two options are named size",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .option("Size", ["S", "M", "s"]),
                    "the value s twice",
                ),
                (
                    Product::make("Mug").price(usd("9.00")).stock(-1),
                    ".stock(..)",
                ),
                (
                    Product::make("Mug").price(usd("9.00")).low_stock_at(-1),
                    "low_stock_at",
                ),
                (Product::make("!!!").price(usd("9.00")), ".handle(..)"),
                (
                    Product::make("x".repeat(256)).price(usd("9.00")),
                    "The title is longer than 255",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .handle("h".repeat(256)),
                    "The handle is longer than 255",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .option("Size", ["x".repeat(256)]),
                    "A value is longer than 255",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .option("Size", ["s".repeat(200)])
                        .option("Colour", ["c".repeat(200)]),
                    "The variant title",
                ),
                (
                    (0..13).fold(Product::make("Mug").price(usd("9.00")), |mug, i| {
                        mug.option(format!("Option {i}"), ["One"])
                    }),
                    "at most 12 options",
                ),
                (Product::make("Mug").price(usd("-1.00")), "A price"),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .compare_at(usd("-1.00")),
                    "A price",
                ),
                (
                    Product::make("Mug").price(usd("9.00")).weight_grams(-1),
                    ".weight_grams(..)",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .dimensions_mm(1, 1, -1),
                    ".dimensions_mm(..)",
                ),
                (
                    Product::make("Mug").price(usd("9.00")).stock(1_000_000_001),
                    "1,000,000,000",
                ),
                (
                    Product::make("Mug")
                        .price(usd("9.00"))
                        .low_stock_at(1_000_000_001),
                    "1,000,000,000",
                ),
            ];
            for (pending, fix) in refusals {
                let refused = error(&pending.await.unwrap_err());
                assert!(matches!(refused, Error::Invalid { .. }), "{refused}");
                assert!(refused.to_string().contains(fix), "{refused} names {fix}");
            }
            assert_eq!(rows("inventory_products").await, 0);
        })
        .await;
}

#[tokio::test]
async fn a_taken_handle_or_sku_is_refused() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            Product::make("Mug")
                .price(usd("9.00"))
                .sku("MUG")
                .await
                .unwrap();

            let given = Product::make("Cup").handle("mug").price(usd("7.00")).await;
            let taken = error(&given.unwrap_err());
            assert_eq!(
                taken,
                Error::HandleTaken {
                    handle: "mug".into()
                }
            );
            assert!(
                taken.to_string().contains("pass another .handle(..)"),
                "{taken}"
            );
            let same_sku = Product::make("Cup").price(usd("7.00")).sku("MUG").await;
            assert_eq!(
                error(&same_sku.unwrap_err()),
                Error::SkuTaken { sku: "MUG".into() }
            );
            assert_eq!(rows("inventory_products").await, 1);
        })
        .await;
}

#[tokio::test]
async fn a_repeated_title_takes_the_next_free_handle() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mut handles = Vec::new();
            for _ in 0..3 {
                let tee = Product::make("Tee").price(usd("9.00")).await.unwrap();
                handles.push(tee.handle);
            }
            assert_eq!(handles, ["tee", "tee-2", "tee-3"]);

            Product::make("Tee")
                .handle("tee-5")
                .price(usd("9.00"))
                .await
                .unwrap();
            Product::make("Teeshirt").price(usd("9.00")).await.unwrap();
            let tee = Product::make("Tee").price(usd("9.00")).await.unwrap();
            assert_eq!(tee.handle, "tee-4");
            let tee = Product::make("Tee").price(usd("9.00")).await.unwrap();
            assert_eq!(tee.handle, "tee-6");
        })
        .await;
}

#[tokio::test]
async fn servers_making_one_title_each_take_a_free_handle() {
    let cluster = cluster(3).await;
    let made = cluster
        .race(6, |_| {
            Box::pin(async {
                Product::make("Tee")
                    .price(usd("9.00"))
                    .stock(1)
                    .await
                    .map(|tee| tee.handle)
                    .map_err(|e| error(&e))
            })
        })
        .await;
    let mut handles: Vec<String> = made.into_iter().map(Result::unwrap).collect();
    handles.sort();
    assert_eq!(
        handles,
        ["tee", "tee-2", "tee-3", "tee-4", "tee-5", "tee-6"]
    );
    cluster
        .on(0, async || {
            assert_eq!(rows("inventory_variants").await, 6);
            assert_eq!(stock_adjusted().await, 6);
        })
        .await;
}

#[tokio::test]
async fn servers_making_the_same_product_make_it_once() {
    let cluster = cluster(3).await;
    let made = cluster
        .race(6, |_| {
            Box::pin(async {
                Product::make("Mug")
                    .price(usd("9.00"))
                    .sku("MUG")
                    .stock(5)
                    .await
                    .map_err(|e| error(&e))
            })
        })
        .await;
    assert_eq!(made.iter().filter(|made| made.is_ok()).count(), 1);
    for refused in made.iter().filter_map(|made| made.as_ref().err()) {
        assert_eq!(*refused, Error::SkuTaken { sku: "MUG".into() });
    }
    cluster
        .on(0, async || {
            assert_eq!(rows("inventory_products").await, 1);
            assert_eq!(rows("inventory_variants").await, 1);
            assert_eq!(stock_adjusted().await, 1);
        })
        .await;
}

#[tokio::test]
async fn a_product_is_activated_archived_and_drafted() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mut shirt = Product::make("T-shirt")
                .price(usd("19.00"))
                .option("Size", ["S", "M"])
                .await
                .unwrap();
            let mut medium = variants(&shirt).await.remove(1);
            medium
                .update()
                .status(ProductStatus::Archived)
                .await
                .unwrap();
            async fn on_sale(product: &Product) -> Vec<bool> {
                let mut on_sale = Vec::new();
                for variant in variants(product).await {
                    on_sale.push(variant.on_sale().await.unwrap());
                }
                on_sale
            }

            shirt.activate().await.unwrap();
            assert_eq!(shirt.status, ProductStatus::Active);
            assert_eq!(on_sale(&shirt).await, [true, false]);
            shirt.archive().await.unwrap();
            assert_eq!(on_sale(&shirt).await, [false, false]);
            shirt.draft().await.unwrap();
            let read = Product::find(shirt.id).await.unwrap().unwrap();
            assert_eq!(read.status, ProductStatus::Draft);
        })
        .await;
}

#[tokio::test]
async fn lookups_find_variants_products_and_skus() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let shirt = shirt().await;
            let mug = Product::make("Mug").price(usd("9.00")).await.unwrap();

            let found = shirt.variant(["M", "Blue"]).await.unwrap().unwrap();
            assert_eq!(found.title, "M / Blue");
            assert!(shirt.variant(["M"]).await.unwrap().is_none());
            assert!(shirt.variant(["M", "Blue", "S"]).await.unwrap().is_none());
            assert!(shirt.variant(["M", "Green"]).await.unwrap().is_none());
            assert!(shirt.variant(["Blue", "M"]).await.unwrap().is_none());
            assert_eq!(mug.variant([]).await.unwrap().unwrap().title, "Mug");

            let by_sku = Variant::find_by_sku("TS-M-BLUE").await.unwrap().unwrap();
            assert_eq!(by_sku.id, found.id);
            assert!(Variant::find_by_sku("TS-M-GREEN").await.unwrap().is_none());

            let by_handle = Product::find_by_handle("t-shirt").await.unwrap().unwrap();
            assert_eq!(by_handle.id, shirt.id);
            assert!(Product::find_by_handle("hat").await.unwrap().is_none());

            let active = Product::active().get().await.unwrap();
            assert_eq!(active.iter().map(|p| p.id).collect::<Vec<_>>(), [shirt.id]);
        })
        .await;
}

#[tokio::test]
async fn adding_a_value_makes_its_mixes() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let shirt = shirt().await;
            let mut first = variants(&shirt).await.remove(0);
            first
                .update()
                .price(Prices::new(usd("21.00")))
                .await
                .unwrap();
            let events = stock_adjusted().await;

            let extra_large = shirt.add_value("Size", "XL").await.unwrap();
            let made: Vec<(&str, Option<&str>, i64)> = extra_large
                .iter()
                .map(|v| (v.title.as_str(), v.sku.as_deref(), v.position))
                .collect();
            assert_eq!(
                made,
                [
                    ("XL / Red", Some("TS-XL-RED"), 6),
                    ("XL / Blue", Some("TS-XL-BLUE"), 7)
                ]
            );
            for variant in &extra_large {
                assert_eq!(variant.price.base(), usd("21.00"), "priced as the first");
                assert_eq!(variant.status, ProductStatus::Active);
                let stock = variant.stock().await.unwrap();
                assert_eq!((stock.on_hand, stock.tracked), (0, true));
                assert_eq!(variant.movements().count().await.unwrap(), 0);
            }
            assert_eq!(stock_adjusted().await, events);

            let green = shirt.add_value("Colour", "Green").await.unwrap();
            let titles: Vec<&str> = green.iter().map(|v| v.title.as_str()).collect();
            assert_eq!(
                titles,
                ["S / Green", "M / Green", "L / Green", "XL / Green"]
            );
            assert_eq!(variants(&shirt).await.len(), 12);
            let found = shirt.variant(["XL", "Green"]).await.unwrap().unwrap();
            assert_eq!(found.sku.as_deref(), Some("TS-XL-GREEN"));

            let unknown = shirt.add_value("Fit", "Slim").await.unwrap_err();
            assert!(error(&unknown).to_string().contains("Size, Colour"));
            let again = shirt.add_value("Size", "xl").await.unwrap_err();
            assert!(matches!(error(&again), Error::Invalid { .. }));
            let long = shirt.add_value("Size", "x".repeat(256)).await.unwrap_err();
            assert!(error(&long).to_string().contains("longer than 255"));
            assert_eq!(variants(&shirt).await.len(), 12, "nothing was written");
        })
        .await;
}

#[tokio::test]
async fn added_variants_have_no_sku_unless_the_first_follows_the_rule() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let plain = Product::make("Cap")
                .price(usd("12.00"))
                .option("Colour", ["Red"])
                .await
                .unwrap();
            assert_eq!(
                plain.add_value("Colour", "Blue").await.unwrap()[0].sku,
                None
            );

            let shirt = shirt().await;
            let mut first = variants(&shirt).await.remove(0);
            first
                .update()
                .sku(Some("SMALL-RED".to_owned()))
                .await
                .unwrap();
            assert_eq!(shirt.add_value("Size", "XL").await.unwrap()[0].sku, None);
        })
        .await;
}

#[tokio::test]
async fn adding_a_value_past_the_most_variants_is_refused() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let poster = Product::make("Poster")
                .price(usd("15.00"))
                .option("Print", (0..1024).map(|n| n.to_string()))
                .option("Size", ["A3", "A2"])
                .await
                .unwrap();
            let refused = poster.add_value("Size", "A1").await.unwrap_err();
            assert_eq!(
                error(&refused),
                Error::TooManyVariants {
                    variants: 3072,
                    most: 2048
                }
            );
        })
        .await;
}

#[tokio::test]
async fn servers_adding_values_at_once_make_every_mix() {
    let cluster = cluster(3).await;
    let shirt = cluster
        .on(0, async || {
            Product::make("T-shirt")
                .price(usd("19.00"))
                .option("Size", ["S", "M"])
                .option("Colour", ["Red", "Blue"])
                .await
                .unwrap()
        })
        .await;
    let added = [
        ("Size", "L"),
        ("Size", "XL"),
        ("Colour", "Green"),
        ("Colour", "Black"),
    ];
    let made = cluster
        .race(added.len(), |i| {
            let shirt = shirt.clone();
            Box::pin(async move {
                let (option, value) = added[i];
                shirt.add_value(option, value).await.unwrap().len()
            })
        })
        .await;
    assert_eq!(made.iter().sum::<usize>(), 16 - 4);
    cluster
        .on(0, async || {
            assert_eq!(variants(&shirt).await.len(), 16);
            for size in ["S", "M", "L", "XL"] {
                for colour in ["Red", "Blue", "Green", "Black"] {
                    let found = shirt.variant([size, colour]).await.unwrap();
                    assert!(found.is_some(), "{size} / {colour} was made");
                }
            }
        })
        .await;
}

#[cfg(feature = "organization")]
fn organization(id: i64, slug: &str) -> laravel_organization::Organization {
    serde_json::from_value(serde_json::json!({
        "id": id, "owner_id": 1, "name": slug, "slug": slug, "personal": false,
        "settings": {}, "deleted_at": null, "suspended_at": null,
        "created_at": "2026-12-13T09:00:00Z", "updated_at": "2026-12-13T09:00:00Z",
    }))
    .unwrap()
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn each_organization_has_a_catalogue_of_its_own() {
    use laravel_organization::Organization;

    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let mut mugs = Vec::new();
            for (id, slug) in [(1, "acme"), (2, "globex")] {
                organization(id, slug).make_current();
                let mug = Product::make("Mug")
                    .price(usd("9.00"))
                    .sku("MUG")
                    .active()
                    .await
                    .unwrap();
                assert_eq!(mug.organization_id, id);
                mugs.push(mug);
            }

            for (mug, (id, slug)) in mugs.iter().zip([(1, "acme"), (2, "globex")]) {
                organization(id, slug).make_current();
                assert_eq!(
                    Product::find_by_handle("mug").await.unwrap().unwrap().id,
                    mug.id
                );
                let variant = Variant::find_by_sku("MUG").await.unwrap().unwrap();
                assert_eq!(variant.product_id, mug.id);
                assert_eq!(Product::active().count().await.unwrap(), 1);
            }
            Organization::forget_current();
            assert!(Product::find_by_handle("mug").await.unwrap().is_none());
        })
        .await;
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn another_organizations_stock_cant_be_changed() {
    use laravel_organization::Organization;

    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            organization(1, "acme").make_current();
            let mug = Product::make("Mug")
                .price(usd("9.00"))
                .option("Colour", ["Red"])
                .stock(5)
                .active()
                .await
                .unwrap();

            organization(2, "globex").make_current();
            // Plain Variant::find isn't scoped, so an id from a request may be another's.
            let theirs = Variant::find(variants(&mug).await[0].id)
                .await
                .unwrap()
                .unwrap();
            let cart = common::cart().await;
            let not_found = Error::NotInOrganization { product_id: mug.id };
            let refusals = [
                cart.hold(&theirs, 1).await.map(drop),
                Inventory::restock(&theirs, 100).await.map(drop),
                Inventory::settings(&theirs).tracked(false).await.map(drop),
                mug.add_value("Colour", "Blue").await.map(drop),
                mug.clone().archive().await,
            ];
            for refused in refusals {
                assert_eq!(error(&refused.unwrap_err()), not_found);
            }
            let stock = theirs.stock().await.unwrap();
            assert_eq!((stock.on_hand, stock.held, stock.tracked), (5, 0, true));
            assert_eq!(variants(&mug).await.len(), 1);

            // A job that works across organizations has none current.
            Organization::forget_current();
            Inventory::restock(&theirs, 1).await.unwrap();
            assert_eq!(theirs.stock().await.unwrap().on_hand, 6);
        })
        .await;
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn the_scoped_lookups_find_only_the_current_organizations() {
    use laravel_organization::{BelongsToTenant, Organization};

    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            organization(1, "acme").make_current();
            let mug = Product::make("Mug")
                .price(usd("9.00"))
                .active()
                .await
                .unwrap();
            let variant = variants(&mug).await.remove(0);
            let found = Variant::scoped().find(variant.id).await.unwrap();
            assert_eq!(found.map(|found| found.id), Some(variant.id));
            assert!(Product::scoped().find(mug.id).await.unwrap().is_some());

            organization(2, "globex").make_current();
            assert!(Variant::scoped().find(variant.id).await.unwrap().is_none());
            assert!(Product::scoped().find(mug.id).await.unwrap().is_none());
            // laravel-rust's own find has no scope; the escape reads every organization's.
            assert!(Variant::find(variant.id).await.unwrap().is_some());
            let every = Variant::without_organization_scope().count().await.unwrap();
            assert_eq!(every, 1);

            // With none current, as laravel-organization's scope does, it finds nothing.
            Organization::forget_current();
            assert!(Variant::scoped().find(variant.id).await.unwrap().is_none());
        })
        .await;
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn a_guests_hold_is_checked_against_the_shop_it_names() {
    use laravel_organization::Organization;

    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let (acme, globex) = (organization(1, "acme"), organization(2, "globex"));
            acme.make_current();
            let mug = Product::make("Mug")
                .price(usd("9.00"))
                .stock(5)
                .active()
                .await
                .unwrap();
            let variant = variants(&mug).await.remove(0);

            // A guest's request has no organization current, so the storefront names its shop.
            Organization::forget_current();
            let cart = common::cart().await;
            let refused = cart.hold(&variant, 1).in_organization(&globex).await;
            let not_found = Error::NotInOrganization { product_id: mug.id };
            assert_eq!(error(&refused.unwrap_err()), not_found);
            assert_eq!(variant.stock().await.unwrap().held, 0);

            let hold = cart.hold(&variant, 2).in_organization(&acme).await.unwrap();
            assert_eq!(hold.quantity, 2);
            assert_eq!(variant.stock().await.unwrap().held, 2);
        })
        .await;
}
