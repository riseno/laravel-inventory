use laravel::db::{self, Transaction};
use laravel_currency::MoneyBlueprint;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // `organization_id` is 0 without the `organization` feature, so turning the feature on later needs
    // no migration.
    tx.schema()
        .create("inventory_products", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.string("handle");
            table.string("title");
            table.text("description").nullable();
            table.string("status").length(16).default("draft");
            table.timestamps();
            table.unique(["organization_id", "handle"]);
            table.index(["organization_id", "status"]);
        })
        .await?;

    tx.schema()
        .create("inventory_product_options", |table| {
            table.id();
            table.foreign_id("product_id").references("inventory_products").cascade_on_delete();
            table.string("name");
            table.big_integer("position").default(0);
            table.timestamps();
            table.unique(["product_id", "name"]);
        })
        .await?;

    tx.schema()
        .create("inventory_option_values", |table| {
            table.id();
            table.foreign_id("option_id").references("inventory_product_options").cascade_on_delete();
            table.string("value");
            table.big_integer("position").default(0);
            table.unique(["option_id", "value"]);
        })
        .await?;

    // `signature` is the variant's option value ids, sorted and joined by commas, so two variants
    // of a product can't have the same values. Weights and sizes are whole grams and millimetres.
    tx.schema()
        .create("inventory_variants", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.foreign_id("product_id").references("inventory_products").cascade_on_delete();
            table.string("sku").length(64).nullable();
            table.string("title");
            table.string("signature").default("");
            table.big_integer("position").default(0);
            table.prices("price");
            table.json("compare_at").nullable();
            table.big_integer("weight_grams").nullable();
            table.big_integer("length_mm").nullable();
            table.big_integer("width_mm").nullable();
            table.big_integer("height_mm").nullable();
            table.string("status").length(16).default("draft");
            table.timestamps();
            table.unique(["organization_id", "sku"]);
            table.unique(["product_id", "signature"]);
        })
        .await?;

    tx.schema()
        .create("inventory_variant_values", |table| {
            table.foreign_id("variant_id").references("inventory_variants").cascade_on_delete();
            table.foreign_id("value_id").references("inventory_option_values").cascade_on_delete();
            table.primary(["variant_id", "value_id"]);
        })
        .await?;

    // One row per variant and location; every variant's is location 0 until locations come.
    // `on_hand` and `held` change only by conditional updates, and the check backs them up: no
    // more can be held than is on hand, unless the variant takes backorders.
    tx.schema()
        .create("inventory_stock_levels", |table| {
            table.id();
            table.foreign_id("variant_id").references("inventory_variants").cascade_on_delete();
            table.big_integer("location_id").default(0);
            table.big_integer("on_hand").default(0);
            table.big_integer("held").default(0);
            table.boolean("tracked").default(true);
            table.boolean("allow_backorder").default(false);
            table.big_integer("low_stock_at").nullable();
            table.timestamps();
            table.unique(["variant_id", "location_id"]);
            table.check(
                "inventory_stock_levels_held",
                db::raw!("held >= 0 AND (allow_backorder OR on_hand >= held)"),
            );
        })
        .await?;

    // `active_key` is `{owner_type}:{owner_id}:{stock_level_id}` while the hold is active and NULL
    // after, so an owner has one active hold of a stock row.
    tx.schema()
        .create("inventory_holds", |table| {
            table.id();
            table.foreign_id("variant_id").references("inventory_variants").cascade_on_delete();
            table.foreign_id("stock_level_id").references("inventory_stock_levels").cascade_on_delete();
            table.string("owner_type");
            table.big_integer("owner_id");
            table.big_integer("quantity");
            table.string("status").length(16);
            table.boolean("counted").default(true);
            table.timestamp("expires_at");
            table.string("active_key").nullable().unique();
            table.timestamps();
            table.index(["status", "expires_at"]);
            table.index(["owner_type", "owner_id", "status"]);
            table.check("inventory_holds_quantity", db::raw!("quantity > 0"));
        })
        .await?;

    // The append-only log: every change to `on_hand` or `held`, with the totals after it. The
    // model refuses updates and deletes; a deleted variant takes its log with it, so
    // archive a variant to keep its history.
    tx.schema()
        .create("inventory_movements", |table| {
            table.id();
            table.foreign_id("stock_level_id").references("inventory_stock_levels").cascade_on_delete();
            table.foreign_id("variant_id").references("inventory_variants").cascade_on_delete();
            table.string("reason").length(16);
            table.big_integer("on_hand_change");
            table.big_integer("held_change");
            table.big_integer("on_hand_after");
            table.big_integer("held_after");
            table.big_integer("hold_id").nullable();
            table.string("reference_type").nullable();
            table.big_integer("reference_id").nullable();
            table.text("note").nullable();
            table.string("idempotency_key").length(128).nullable();
            table.timestamp("created_at").nullable();
            table.unique(["stock_level_id", "idempotency_key"]);
            table.index(["variant_id", "id"]);
        })
        .await?;

    tx.schema()
        .create("inventory_outbox", |table| {
            table.id();
            table.string("event_id").length(26).unique();
            table.string("name").length(64);
            table.long_text("payload");
            table.big_integer("attempts").default(0);
            table.timestamp("locked_until").nullable();
            table.timestamp("published_at").nullable();
            table.text("last_error").nullable();
            table.timestamp("created_at").nullable();
            table.index(["published_at", "id"]);
        })
        .await?;

    tx.schema()
        .create("inventory_inbox", |table| {
            table.string("consumer").length(128);
            table.string("event_id").length(26);
            table.timestamp("created_at").nullable();
            table.primary(["consumer", "event_id"]);
        })
        .await
}
