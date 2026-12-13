# API sketch

Written before the code, as the owner's rule 1 asks. It shows the public API on one screen, the
concepts it has and the ones it leaves out, and why. The README and `docs/api.md` describe what
shipped. This sketch stays as the design, and every part of pass 1 builds against it.

## The whole package in one screen

```rust,ignore
use laravel_inventory::prelude::*;

// Setup: src/app.rs and the models that hold stock
providers.add(InventoryServiceProvider::new());
impl HoldsStock for Cart {}                                       // as Cashier's Billable
impl HoldsStock for Order {}

// Catalogue: a product, its options, and a variant for each mix of their values
let shirt = Product::make("T-shirt")
    .price(Money::of("19.00", "USD")?)                            // every variant's, until one changes it
    .option("Size", ["S", "M", "L"])
    .option("Colour", ["Red", "Blue"])
    .stock(10)                                                    // each of the 6 variants, as a restock
    .active()                                                     // on sale now; drafts are the default
    .save().await?;
let mug = Product::make("Mug").price(Money::of("9.00", "USD")?).sku("MUG").stock(40).save().await?;  // one variant
let variant = shirt.variant(["S", "Red"]).await?;                 // Some(Variant "T-shirt S / Red")
let variant = Variant::find_by_sku("MUG").await?;                 // in the current organization

// Stock
variant.stock().await?;                                           // Stock { on_hand: 10, held: 2, available: 8, .. }
variant.stock().await?.can_hold(3);                               // true

// Holds: a cart keeps what it shows, an order what it sells
let hold = Inventory::hold(&variant, 2).for_(&cart).await?;      // 15 minutes; Err(NotEnoughStock) when short
Inventory::hold(&variant, 3).for_(&cart).expires_in(30.minutes()).await?;  // now 3, for 30 minutes
Inventory::transfer(&cart, &order).await?;                        // at checkout, with no gap between them
Inventory::commit(&order).await?;                                 // paid: held becomes sold
Inventory::release(&cart).await?;                                 // emptied: every hold goes back
hold.release().await?;                                            // or one at a time; hold.commit() too

// Adjustments: each one a movement with a reason
Inventory::restock(&variant, 24).because("PO-1042").await?;
Inventory::correct(&variant, 37).because("stocktake").await?;    // on hand is 37 now
Inventory::damage(&variant, 2).await?;
Inventory::returned(&variant, 1).reference(&order).await?;
Inventory::set(&variant).allow_backorder(true).low_stock_at(5).await?;
variant.movements().get().await?;                                 // Vec<Movement>, newest first

// Schedule (registered by the provider): inventory:sweep every minute, the outbox every second

// Tests
let variant = laravel_inventory::testing::variant(10).await;      // an active product with 10 in stock
laravel_inventory::testing::assert_available(&variant, 8).await;
```

## Concepts, and only these

| Concept | What it is |
| --- | --- |
| `Product` | A model: what a shop sells, with a handle, a title, a description and a status |
| `ProductOption`, `OptionValue` | Models: a way a product varies, such as Size, and its values, such as S, M and L |
| `Variant` | A model: one thing on the shelf, with a SKU, a price list, a compare-at price, weight, size and status |
| `ProductStatus` | `Draft`, `Active`, `Archived`, for products and variants; a variant is on sale when both are active |
| `Stock` | What `variant.stock()` reads: on hand, held, available, and how the variant is stocked |
| `HoldsStock` | A trait for the models that hold stock, such as a cart or an order |
| `Hold` | A model: some of a variant kept for one owner until it expires, is released, or is sold |
| `Movement` | A model: one row of the append-only stock log, with a reason and the totals after it |
| `MovementReason` | `Hold`, `Release`, `Expire`, `Commit`, `Restock`, `Correct`, `Damage`, `Return` |
| `Inventory` | The facade: `hold`, `release`, `transfer`, `commit`, `restock`, `correct`, `damage`, `returned`, `set` |
| `InventoryConfig` | The settings, from `INVENTORY_*` variables |
| Events | `StockHeld`, `StockReleased`, `StockCommitted`, `StockAdjusted`, `LowStock`, through an outbox |

Left out of pass 1: locations, bundles, digital goods and categories. Every stock row already
has a `location_id` of 0, and holds and movements point at their stock row, so locations add a
table and an `.at(&location)` on the builders without changing a column or a signature.

## Names, and why

- **`Product::make(..)`**: `#[model]` already gives every model a `create()`, so the builder takes
  Laravel's other word, as laravel-invoices' `Invoice::make()` and laravel-rewards'
  `Reward::make()` do. `save()` writes the product, its options and its variants in one
  transaction; the builder is also awaitable.
- **Options generate the variants.** Each mix of one value from every option is a variant, titled
  `S / Red`, with the product's SKU and the values joined by `-` (`TS-S-RED`), the product's price
  and its stock. A product with no options has one variant, titled after the product.
- **`variant.stock()` returns a `Stock`, not the row.** It's a value, so when locations come it
  can add their rows up without changing the type. `available` is `on_hand - held`, which goes
  below 0 only when backorders are allowed.
- **`Inventory::hold(&variant, 2).for_(&cart)`**: the owner's line. `for` is a keyword, so the
  method is `for_`. A hold *sets* what the owner keeps of that variant: holding 3 after holding 2
  keeps 3, not 5, and starts the time again. A cart that changes a line's quantity calls it
  again, and a request sent twice holds once.
- **`expires_in(30.minutes())`**: `laravel::time::ToSpan`, which the prelude brings in. There is no
  `minutes(15)` function in laravel-rust 0.3, and a second way to write a duration would be one
  too many.
- **`transfer`, then `commit`**: at checkout the cart's holds become the order's in one
  transaction, so nothing can take the stock between them. When the order is paid, `commit`
  turns them into sales: held and on hand both drop. Shipping is the orders package's.
- **`returned`**, not `return`, which is a keyword. **`correct`** sets the count from a stocktake;
  the others add or take away what they name.
- **`because(note)`** on adjustments, **`reference(&model)`** to point at what caused one, and
  **`key(..)`**: a key is unique per stock row, and a second adjustment with it returns the first
  movement and records no event, so a webhook delivered twice restocks once.

## Every public item

`✓` is in the foundation already; the rest is each later step's to build, with this signature.

### Setup

```rust,ignore
InventoryServiceProvider::new() -> Self                    // ✓ migrations, inventory:sweep, the outbox tick
impl HoldsStock for Cart {}                                // ✓ Key: u64 or i64
cart.holds() -> db::Builder<Hold>                          // ✓ its active holds
```

### Settings (`InventoryConfig`, ✓)

| Variable | Default | What it sets |
| --- | --- | --- |
| `INVENTORY_HOLD_MINUTES` | `15` | How long a hold lasts when it doesn't say |

### Catalogue (step 3)

```rust,ignore
Product::make(title) -> PendingProduct
PendingProduct
    .handle(handle)                    // default: the title's slug; unique in the organization
    .description(text)
    .price(Money)  .prices(Prices)     // one is required: Err(Invalid) names it
    .compare_at(Money)                 // the "was" price, shown struck through
    .option(name, values)              // in order; up to 2048 variants: Err(TooManyVariants)
    .sku(prefix)                       // default: none, and each variant's sku is `None` until set
    .weight_grams(i64)  .dimensions_mm(length, width, height)
    .stock(i64)  .tracked(bool)  .allow_backorder(bool)  .low_stock_at(i64)
    .active()                          // default: Draft
    .save() -> Product                 // or await it; Err(HandleTaken), Err(SkuTaken)

Product fields: id, organization_id, handle, title, description, status, created_at, updated_at   // ✓
product.options: HasMany<ProductOption>  product.variants: HasMany<Variant>                       // ✓
product.variant(values: impl IntoIterator<Item = &str>) -> Option<Variant>
product.add_value(option, value) -> Vec<Variant>       // the new variants, priced as the first, 0 in stock
Product::find_by_handle(handle) -> Option<Product>     // in the current organization
Product::active() -> db::Builder<Product>              // on sale, in the current organization

ProductOption fields: id, product_id, name, position; .values: HasMany<OptionValue>             // ✓
OptionValue fields: id, option_id, value, position                                               // ✓

Variant fields: id, organization_id, product_id, sku, title, position, price: Prices,
    compare_at: Option<Json<Prices>>, weight_grams, length_mm, width_mm, height_mm,
    status, created_at, updated_at                                                               // ✓
variant.product: BelongsTo<Product>  variant.values: BelongsToMany<OptionValue>                  // ✓
variant.update().sku(..).price(..).status(..)          // ✓ generated; a taken SKU is a unique violation
Variant::find_by_sku(sku) -> Option<Variant>           // in the current organization
variant.on_sale() -> bool                              // ✓ it and its product are Active
```

- Prices come from laravel-currency: `variant.price.in_currency("EUR")` converts, and a price set
  in a currency wins over a conversion. `compare_at` is a price list too, kept as JSON.
- Weights and sizes are whole grams and millimetres, so they add up exactly; the app converts
  them for display.
- `stock(n)` writes one `Restock` movement for each variant, through the same engine as
  `Inventory::restock`.

### Stock (✓)

```rust,ignore
variant.stock() -> Stock                                   // ✓ a variant never stocked reads 0
#[non_exhaustive] pub struct Stock {
    pub on_hand: i64, pub held: i64, pub available: i64,
    pub tracked: bool, pub allow_backorder: bool, pub low_stock_at: Option<i64>,
}
stock.can_hold(n) -> bool                                  // ✓ untracked, backordered, or available >= n
stock.in_stock() -> bool                                   // ✓ can_hold(1)
variant.movements() -> db::Builder<Movement>               // ✓ newest first

StockLevel                                                 // ✓ the row: one variant at one location
Movement fields: id, stock_level_id, variant_id, reason, on_hand_change, held_change,
    on_hand_after, held_after, hold_id, reference_type, reference_id, note, idempotency_key, created_at   // ✓
```

A movement can't be changed or deleted: both refuse, and say to write a correcting adjustment.

### Holds (step 2)

```rust,ignore
Inventory::hold(&Variant, quantity: i64) -> HoldRequest    // not awaitable: it needs an owner
HoldRequest .for_(&M: HoldsStock) -> PendingHold
PendingHold .expires_in(impl Into<ExactDuration>)          // awaits to Hold
    // Err(NotEnoughStock { available }), Err(NotForSale), Err(Invalid) for a quantity below 1
Inventory::release(&M) -> Vec<Hold>                        // every active hold of M
Inventory::transfer(&from: &M, &to: &N) -> PendingTransfer // .expires_in(..); awaits to Vec<Hold>
Inventory::commit(&M) -> Vec<Hold>                         // every active hold of M; Err(HoldExpired)
Inventory::sweep() -> u64                                  // what inventory:sweep runs: holds expired

hold.release() -> Hold                                     // Err(HoldNotActive)
hold.commit() -> Hold                                      // Err(HoldExpired), Err(HoldNotActive)
Hold fields: id, variant_id, stock_level_id, owner_type, owner_id, quantity, status,
    counted, expires_at, created_at, updated_at            // ✓
HoldStatus::{Active, Released, Expired, Committed}         // ✓
hold.owner::<M>() -> Option<M>                             // ✓
```

- A hold takes stock with one conditional update, `held = held + n WHERE allow_backorder OR
  on_hand - held >= n`, which a CHECK constraint backs: two servers can't both take the last one.
  Operations on several variants lock their stock rows in id order.
- Times are the database's: `expires_at` is written and compared with the database clock, so
  servers whose clocks disagree still agree on what has expired.
- A hold whose time is up is expired, whether or not the sweep has run: `commit` refuses it with
  `HoldExpired`, and the fix is to hold again. The sweep takes expired holds with `SKIP LOCKED`
  (SQLite runs one writer anyway) and changes each from `Active` once, so each is released once.
- A variant that isn't tracked never runs out: its holds are `counted: false` and change no stock.
- `transfer` adds the cart's quantities to any the order holds already of the same variant.

### Adjustments (step 4)

```rust,ignore
Inventory::restock(&Variant, quantity) -> PendingAdjustment    // on hand + quantity
Inventory::correct(&Variant, on_hand) -> PendingAdjustment     // on hand = on_hand, from a count
Inventory::damage(&Variant, quantity) -> PendingAdjustment     // on hand - quantity
Inventory::returned(&Variant, quantity) -> PendingAdjustment   // on hand + quantity
PendingAdjustment .because(note) .reference(&impl Model) .key(key)   // awaits to Movement
    // Err(BelowHeld { held }) when it would leave less on hand than is held
Inventory::set(&Variant) -> PendingSettings
PendingSettings .tracked(bool) .allow_backorder(bool) .low_stock_at(impl Into<Option<i64>>)   // 5 or None; awaits to Stock
```

- An adjustment that would leave less on hand than the holds keep is refused, unless the variant
  allows backorders: the holds are promises already made.
- `LowStock` is recorded when a change takes available from above `low_stock_at` to it or below,
  once for each crossing (✓ in the engine).

### Events (✓)

```rust,ignore
StockHeld { id, hold_id, variant_id, owner_type, owner_id, quantity, expires_at }
StockReleased { id, hold_id, variant_id, owner_type, owner_id, quantity, reason }   // Release or Expire
StockCommitted { id, hold_id, variant_id, owner_type, owner_id, quantity }
StockAdjusted { id, movement_id, variant_id, reason, change, on_hand }
LowStock { id, variant_id, available, threshold }
Outbox::publish() -> u64  Outbox::pending() -> u64                         // ✓
Inbox::once(consumer, event_id, work) -> bool                              // ✓ a listener's work, once
```

Each is written to the outbox in the transaction that made the change, and published after it,
at least once: a listener that must not run twice wraps its work in `Inbox::once`.

### Errors (✓)

`laravel_inventory::Error`, each saying what to do next: `NotEnoughStock`, `NotForSale`,
`HoldNotActive`, `HoldExpired`, `BelowHeld`, `HandleTaken`, `SkuTaken`, `TooManyVariants`,
`Invalid`, `Config` and `Money`. `error.is_not_enough_stock()` and the like test a
`laravel::Error`, through the `InventoryError` trait. A JSON request gets 409 (a conflict with
the stock or catalogue as it is) or 422 (an argument), and `{"message", "error"}`.

### Organizations (✓, feature `organization`)

Products and variants have an `organization_id`, 0 without the feature, set from
`Organization::current()` when they are made. Handles and SKUs are unique in an organization,
and `find_by_handle`, `find_by_sku` and `Product::active()` look only in the current one.

### Testing (step 5)

```rust,ignore
laravel_inventory::testing::variant(stock: i64) -> Variant        // an active one-variant product
laravel_inventory::testing::assert_available(&Variant, i64)
laravel_inventory::testing::assert_held(&Variant, i64)
laravel_inventory::testing::assert_moved(&Variant, MovementReason, change: i64)
```
