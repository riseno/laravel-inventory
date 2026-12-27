# laravel-inventory

Products, options, variants and stock for [Laravel Rust](https://github.com/laravel/rust-framework):
holds that never oversell across servers and expire by the database clock, adjustments in an
append-only movement log, and stock events through an outbox.

## At a glance

```toml
laravel-inventory = "0.4"   # features: organization
```

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# #[laravel::model::model] pub struct Order { pub id: u64 }
# impl HoldsStock for Cart {}
# impl HoldsStock for Order {}
# async fn example(providers: &mut laravel::foundation::Providers, cart: Cart, order: Order) -> laravel::Result<()> {
providers.add(InventoryServiceProvider::new());           // src/app.rs; then `cargo run -- migrate`

let shirt = Product::make("T-shirt")
    .price(Money::of("19.00", "USD")?)
    .option("Size", ["S", "M", "L"]).option("Colour", ["Red", "Blue"])   // 6 variants
    .stock(10).active().save().await?;                    // 10 of each, one Restock movement each
let variant = shirt.variant(["S", "Red"]).await?.expect("S / Red exists");

cart.hold(&variant, 2).await?;                            // 15 minutes; Err(NotEnoughStock) when short
cart.transfer_holds_to(&order).await?;                    // checkout: the cart's holds become the order's
order.commit().await?;                                    // paid: held and on hand both drop
Inventory::restock(&variant, 24).because("PO-1042").await?;
# Ok(()) }
```

Every type, method, error, event, setting and table is in the [reference](docs/api.md).

## Contents

- [Install](#install)
- [Create a product with options](#create-a-product-with-options)
- [Find a variant](#find-a-variant)
- [Hold stock for a cart](#hold-stock-for-a-cart)
- [Move holds to an order and commit at payment](#move-holds-to-an-order-and-commit-at-payment)
- [Release, and the sweep](#release-and-the-sweep)
- [Adjust stock](#adjust-stock)
- [Low-stock events](#low-stock-events)
- [Test your app](#test-your-app)
- [Organizations](#organizations)
- [What the package decided](#what-the-package-decided)
- [Limits](#limits)
- [Many servers at once](#many-servers-at-once)
- [Testing the crate](#testing-the-crate)

## Install

This release is for Laravel Rust 0.7; laravel-inventory 0.3 is for Laravel Rust 0.5, 0.2 for Laravel Rust 0.4 and 0.1 for Laravel Rust 0.3.

```toml
[dependencies]
laravel-inventory = "0.4"
# with organizations: features = ["organization"], and see Organizations
```

```rust,no_run
# use laravel::Application;
// src/app.rs
Application::configure().with_providers(|providers| {
    providers.add(laravel_inventory::InventoryServiceProvider::new());
});
```

```rust,no_run
// src/models/cart.rs: a model that keeps stock, as Cashier's Billable is
use laravel::model::model;
use laravel_inventory::HoldsStock;

#[model]
pub struct Cart {
    pub id: u64,
}

impl HoldsStock for Cart {}
```

Then `cargo run -- migrate`: the package keeps ten tables, `inventory_products`,
`inventory_product_options`, `inventory_option_values`, `inventory_variants`,
`inventory_variant_values`, `inventory_stock_levels`, `inventory_holds`, `inventory_movements`,
`inventory_outbox` and `inventory_inbox`. It needs Laravel Rust 0.5 with a database (SQLite,
PostgreSQL or MySQL), and the scheduler's cron entry, as holds expire on a schedule the package
registers itself:

```text
* * * * * cd /path/to/your-app && ./your-app schedule:run >> /dev/null 2>&1
```

The owner of a hold is any model with a `u64` or `i64` key that says `impl HoldsStock`: a cart,
an order, a quote.

## Create a product with options

```rust,no_run
# use laravel_inventory::prelude::*;
# async fn example() -> laravel::Result<()> {
let shirt = Product::make("T-shirt")
    .price(Money::of("19.00", "USD")?)                    // every variant's, until one changes it
    .option("Size", ["S", "M", "L"])
    .option("Colour", ["Red", "Blue"])
    .sku("TS")                                            // TS-S-RED, TS-S-BLUE, ...
    .weight_grams(220)
    .stock(10)                                            // each of the 6 variants, as a Restock
    .active()                                             // on sale now; drafts are the default
    .save().await?;                                       // one transaction

let mug = Product::make("Mug").price(Money::of("9.00", "USD")?).sku("MUG").stock(40).await?; // one variant
# Ok(()) }
```

- Each mix of one value per option is a variant, titled `S / Red`, in option order. A product
  with no options has one variant, titled after the product.
- The handle is the title's slug (`t-shirt`) unless `.handle(..)` says. A second `T-shirt` gets
  `t-shirt-2`, then `t-shirt-3`, even made on two servers at once. Handles and SKUs are unique in
  the organization: a `.handle(..)` or SKU that's taken is `HandleTaken` or `SkuTaken`.
- A price is required (`.price(Money)` or `.prices(Prices)` with prices in several currencies).
  `.compare_at(Money)` is the struck-through "was" price.
- More than 2048 variants is `TooManyVariants`, before anything is written. Add a value to a
  product that exists with `shirt.add_value("Size", "XL").await?`, which makes the new variants,
  priced as the first, with none on hand.
- What the tables can't take is `Invalid` before anything is written: more than 12 options, a
  title, handle, option name, value or variant title over 255 characters, a SKU over 64, a price,
  weight or dimension below 0, and `.stock(..)` or `.low_stock_at(..)` over 1,000,000,000.
- `.tracked(false)` for stock that never runs out, `.allow_backorder(true)` to sell past zero,
  `.low_stock_at(5)` for [`LowStock`](#low-stock-events).
- `shirt.archive().await?` takes it off sale for good, `shirt.draft().await?` while it's being
  written, and `shirt.activate().await?` puts it on sale with its `Draft` variants.
- Reprice one variant with a model update; its stock changes only through `Inventory`:

```rust,no_run
# use laravel_inventory::prelude::*;
use laravel::model::update;

# async fn example(mut variant: Variant) -> laravel::Result<()> {
update!(variant { price: Prices::new(Money::of("21.00", "USD")?) }).await?;
# Ok(()) }
```

## Find a variant

```rust,no_run
# use laravel_inventory::prelude::*;
# async fn example(shirt: Product) -> laravel::Result<()> {
let variant = shirt.variant(["S", "Red"]).await?;         // Option<Variant>, values in option order
let mug = Variant::find_by_sku("MUG").await?;             // in the current organization
let shirt = Product::find_by_handle("t-shirt").await?;
let on_sale = Product::active().limit(20).get().await?;

if let Some(variant) = variant {
    let stock = variant.stock().await?;                   // Stock { on_hand, held, available, .. }
    println!("{}: {} available, can hold 3: {}", variant.title, stock.available, stock.can_hold(3));
    let log = variant.movements().get().await?;           // every change to its stock, newest first
}
# Ok(()) }
```

`shirt.variant([..])` is `None` for the wrong number of values, a value that isn't the option's,
or values out of option order. A variant is on sale (`variant.on_sale().await?`) when it and its
product are both `Active`.

## Hold stock for a cart

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
# async fn example(variant: Variant, cart: Cart) -> laravel::Result<()> {
let hold = cart.hold(&variant, 2).await?;                 // 2 kept for 15 minutes
cart.hold(&variant, 3).expires_in(30.minutes()).await?;   // now 3, for 30 minutes

match cart.hold(&variant, 50).await {
    Err(error) if error.is_not_enough_stock() => println!("sold out"),
    result => { result?; }
}
let line = cart.hold_of(&variant).await?;                 // Option<Hold>: the cart's hold of it
let lines = cart.holds().get().await?;                    // the cart's active holds
# Ok(()) }
```

- A hold *sets* what the owner keeps of a variant: holding 3 after 2 keeps 3, not 5, and starts
  the time again. A cart that changes a line's quantity calls `hold` again, and a request sent
  twice holds once. A hold of 0 is `Invalid`: a removed line is `cart.release().only(&variant)`.
- It takes stock with one conditional update the database's CHECK backs, so two servers can't both
  take the last one: one gets `NotEnoughStock { available, requested }`. `available` counts what
  the owner holds already, as what it could hold.
- `NotForSale` when the variant or its product isn't `Active`. A variant that isn't tracked never
  runs out, and its holds change no stock; holding again once it's tracked takes the stock.
- A hold is of 1 to 1,000,000,000, for 1 second to 30 days: anything else is `Invalid`.
- `cart.holds()` lists `Active` holds, including any past their time that the sweep hasn't reached.
  Find a line's hold with `cart.hold_of(&variant)`, not by a hold id from a request: a transfer
  keeps a hold's id, so a cart's old id can name its order's hold.

## Move holds to an order and commit at payment

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
# #[laravel::model::model] pub struct Order { pub id: u64 }
# impl HoldsStock for Order {}
# async fn example(cart: Cart, order: Order) -> laravel::Result<()> {
// Checkout: the cart's holds become the order's in one transaction, so nothing can take the
// stock between them. An hour to pay.
let holds = cart.transfer_holds_to(&order).expires_in(60.minutes()).await?;

// Paid: held and on hand both drop, all of the order's holds or none
match order.commit().await {
    Ok(sold) => println!("{} lines sold", sold.len()),
    Err(error) if error.is_hold_expired() => { /* hold again, then commit */ }
    Err(error) => return Err(error),
}
# let _ = holds;
# Ok(()) }
```

- `transfer_holds_to` adds the cart's quantity to any hold the order has of the same variant. When the
  holds' `counted` flags differ (a variant's tracking changed between them), the merge writes one
  `Hold` movement for the difference, so `held` always equals what the active counted holds keep.
- A moved hold keeps its id, and the order owns it: the cart's old `Hold` value, read before the
  transfer, is refused with `HoldMoved` by `release()` and `commit()`, and the order's hold stays.
  Use what `transfer_holds_to` returned, or read the holds again (`order.holds().get()`).
- Both are safe to replay: a checkout or payment request sent twice finds nothing left to move or
  sell the second time, and returns `Ok(vec![])`. `.key(..)` is for adjustments only.
- `commit` refuses a hold past its time with `HoldExpired` and sells none: the customer's hold
  ran out, so hold again, then commit. It does so after the sweep too: an order with no active
  hold whose last hold to end expired gets `HoldExpired`, not `Ok(vec![])`. Stock leaves the
  shelf at payment; shipping is another package's.
- `hold.commit()` and `hold.release()` do one hold. A hold that isn't `Active` is
  `HoldNotActive { status }`, and one moved since it was read `HoldMoved`.

## Release, and the sweep

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
# async fn example(cart: Cart, variant: Variant, hold: Hold) -> laravel::Result<()> {
cart.release().await?;                                    // an emptied cart gives every hold back
cart.release().only(&variant).await?;                     // a removed line gives back one variant's
hold.release().await?;                                    // or a hold you have
let expired = Inventory::sweep().await?;                  // what `inventory:sweep` runs: how many
# let _ = expired;
# Ok(()) }
```

- `inventory:sweep` is scheduled every minute, on every server at once: each hold expires once,
  whichever server gets there first. Run it by hand with `cargo run -- inventory:sweep`: it
  prints `Expired 1 hold.` (or `N holds.`) as a status line on stderr, which a test reads with
  `assert_error_output_contains`.
- Times are the database's: `expires_at` is written and compared with the database clock, so
  servers whose clocks disagree still agree on what has expired.
- A hold past its time is expired whether or not the sweep has run: a new hold of the owner's, or
  a transfer, expires it first, and `commit` refuses it with `HoldExpired`, before the sweep or
  after.
- A stock row whose holds can't expire, such as one whose `held` was edited by hand, is logged at
  `error` with its `stock_level_id` and skipped, so the rest still expire.

## Adjust stock

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Order { pub id: u64 }
# async fn example(variant: Variant, order: Order) -> laravel::Result<()> {
Inventory::restock(&variant, 24).because("PO-1042").key("po-1042").await?;
Inventory::correct(&variant, 37).because("stocktake").await?;   // on hand is 37 now
Inventory::damage(&variant, 2).await?;
Inventory::returned(&variant, 1).reference(&order).await?;      // any model with a u64 or i64 key
Inventory::settings(&variant).allow_backorder(true).low_stock_at(5).await?;   // awaits to Stock
# Ok(()) }
```

- Each change is a `Movement`: a reason, the change, and the totals after it. The log is
  append-only: a movement can't be changed or deleted, so a mistake is a correcting adjustment.
- Each awaits to its `Movement`. `.key(..)` makes it once: a second adjustment with the same key on the variant returns the first
  movement and records no event, so a webhook delivered twice restocks once. One with another
  reason or quantity is `KeyReused`. A key has 1 to 128 characters.
- A quantity or count is at most 1,000,000,000, as is `low_stock_at`.
- An adjustment that would leave less on hand than is held is `BelowHeld`, unless backorders are
  allowed. `correct` to the count it has already still logs a movement of 0: the stocktake is the
  record.
- Adjustments to a variant that isn't tracked still count, so turning tracking on later starts from
  a real count.
- `Inventory::settings` changes the settings only: no movement, no event.

## Low-stock events

```rust,no_run
use laravel::event::listener;
use laravel_inventory::{Inbox, LowStock};

#[listener(queued)]
async fn reorder(low: laravel::event::Event<LowStock>) -> laravel::Result<()> {
    Inbox::once("reorder", &low.id, async || {
        // Email purchasing about low.variant_id...
        Ok(())
    })
    .await?;
    Ok(())
}
```

`LowStock { variant_id, available, threshold }` is recorded once each time available falls from
above a variant's `low_stock_at` to it or below, and not again until it rises above and falls
back. The others are `StockHeld`, `StockReleased` (a release or an expiry), `StockCommitted` and
`StockAdjusted`.

- Each event is written to an outbox in the transaction that made the change, so a rolled-back
  change records none, and published after it by a one-second tick that `serve` runs on every
  server. A `#[listener(queued)]` then waits in the queue until a `queue:work` runs it.
- Delivery is **at least once**: a crash before the mark publishes again. A listener that mustn't
  run twice wraps its work in `Inbox::once(consumer, event.id, ..)`, as above.

## Test your app

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
use laravel_inventory::testing;

# async fn example(cart: Cart) -> laravel::Result<()> {
let variant = testing::variant(10).await;                 // an Active one-variant product, 10 on hand
let hold = cart.hold(&variant, 2).await?;
testing::assert_available(&variant, 8).await;
testing::assert_held(&variant, 2).await;
testing::assert_moved(&variant, MovementReason::Hold, 2).await;

testing::expire(&hold).await;                             // its time ran out: the sweep expires it
assert_eq!(Inventory::sweep().await?, 1);
testing::assert_available(&variant, 10).await;

let low = testing::low_stock(variant.id, 2, 5);           // a LowStock for a listener's test
laravel::event::dispatch(low).await?;
# Ok(()) }
```

They read the database, so they hold under `laravel::event::fake()` too, and panic with what
they found (`variant 3 has 10 available (10 on hand, 0 held), not 9`). `assert_moved` checks the
variant's newest movement with that reason: held for a `Hold`, `Release` or `Expire`, and on hand
for the rest.

- Waiting out `expires_in` can't expire a hold in a `#[laravel::test]`: the test runs in one
  transaction, and PostgreSQL's clock stands still inside one. `testing::expire(&hold)` makes it
  run out now.
- `Stock` is `Serialize`, so a handler can return `Json(variant.stock().await?)`.

## Organizations

With the `organization` feature, each laravel-organization organization has a catalogue of its own:
its own handles and SKUs, found from the current organization. The app sets up laravel-organization
as its README says:

```toml
laravel-inventory = { version = "0.4", features = ["organization"] }
laravel-organization = "0.6"
```

```rust,no_run
# #[cfg(feature = "organization")]
# mod example {
use laravel::auth::Authenticate;
use laravel_organization::OrganizationServiceProvider;
use laravel_organization::prelude::*;
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }

# fn example(providers: &mut laravel::foundation::Providers, route: &mut laravel::routing::Router) {
providers.add(OrganizationServiceProvider::<User>::new());     // src/app.rs
route.middleware((Authenticate, IdentifyOrganization)).group(|route| {   // src/routes/api.rs
    // the shop's routes, where the signed-in member's organization is current
# let _ = route;
});
# }
impl HasOrganizations for User {}                              // src/models/user.rs
# }
```

```rust,no_run
# #[cfg(feature = "organization")]
# mod example {
# use laravel_inventory::prelude::*;
use laravel_organization::prelude::*;   // Organization, Scoped, BelongsToTenant

# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
# async fn example(acme: Organization, cart: Cart, id: i64) -> laravel::Result<()> {
// In a request IdentifyOrganization resolved: the current organization's mug
let mug = Product::make("Mug").price(Money::of("9.00", "USD")?).sku("MUG").await?;
let variant = Variant::scoped().find(id).await?;   // None if it's another organization's

// Anywhere else, such as a guest's storefront, name the organization
let found = acme.execute(|| Variant::find_by_sku("MUG")).await?;
if let Some(variant) = found {
    cart.hold(&variant, 1).in_organization(&acme).await?;   // NotInOrganization if it isn't acme's
}
# Ok(()) }

// GET /variants/{variant}: another organization's variant is a 404
pub async fn show(Scoped(variant): Scoped<Variant>) -> laravel::Result<String> {
    Ok(format!("{} available", variant.stock().await?.available))
}
# }
```

- Products and variants get the current organization's id when they're made; outside any
  organization it's 0, as without the feature, so turning it on needs no migration.
- `find_by_handle`, `find_by_sku` and `Product::active()` look only in the current organization.
- **Plain `Product::find(id)`, `Variant::find(id)`, `query()` and the default route binding (a
  `Variant` handler argument) aren't scoped**, so an id from a request may be another
  organization's: laravel-rust's `#[model]` makes them with no scope. The scoped ones are
  laravel-organization's, as `Product` and `Variant` are `BelongsToTenant`:
  `Variant::scoped().find(id)` and the `Scoped<Variant>` route extractor, where another
  organization's variant is `None` or a 404. `Variant::without_organization_scope()` reads every
  organization's, for an admin report. With no organization current, `scoped()` finds nothing.
- When an organization is current, a hold, an adjustment, `Inventory::settings`, `add_value`,
  `activate`, `archive` or `draft` on another's variant or product is refused with
  `NotInOrganization` (a 404), and nothing changes. With none current, as in a console command,
  they work on any.
- A guest has no organization current (`IdentifyOrganization` is for members), so a storefront
  names the shop: `cart.hold(&variant, n).in_organization(&shop)` is checked as the current
  organization is, and `shop.execute(|| Product::find_by_handle("tee"))` finds in it.
- Stock, holds and movements follow their variant: they're not filtered themselves.
- A queued job runs in no organization unless its `middleware()` is laravel-organization's
  `InOrganization`.

## What the package decided

These are the defaults the package chose. Most can be set; none is a promise you can't change.

- **A hold lasts 15 minutes** unless `.expires_in(..)` says, or `INVENTORY_HOLD_MINUTES`, and at
  most 30 days. Under a minute or over 30 days fails at boot.
- **A quantity is at most 1,000,000,000** in one hold, adjustment, count or opening stock, so a
  stock row's sums can't overflow.
- **Stock leaves the shelf at payment**: `commit` drops on hand and held together. Shipping is
  another package's.
- **Weights and sizes are whole grams and millimetres**, so they add up exactly. Convert them for
  display.
- **A product has at most 2048 variants.**
- **A SKU is optional, and unique in the organization** when set, as is a handle.
- **A hold sets the quantity**, rather than adding to it.
- **An adjustment can't leave less on hand than is held** (`BelowHeld`), unless the variant allows
  backorders.
- **A stock row can't be made with stock**: it starts at 0, and stock arrives by `restock`, so the
  log misses nothing.
- **A variant's `status` is `Draft` until `.active()`**, and it's on sale only when its product is
  `Active` too.
- **Refusals answer HTTP 409** (a conflict with the stock or catalogue as it is) **or 422** (an
  argument), another organization's variant 404, and a wrong setting 500. A JSON request gets
  `{"message", "error", ..}`, with the plain `message` for a customer; see
  [Errors](docs/api.md#errors).
- **Deleting a variant deletes its stock rows, holds and movements.** Archive it to keep its
  history.

## Limits

- **A mass update skips the hooks and the log.** `StockLevel::query().update()..`, `update_values`
  and `db::table(..)` run no model hooks, so the model's refusal to change `on_hand` or `held`
  covers instance updates only. The table's CHECK still refuses an oversell, but such a write is
  missing from the movement log. Change stock only through `Inventory`.
- **No multiple locations yet.** Every stock row is location 0. Holds and movements point at their
  stock row, so locations will add a table and an `.at(&location)` without changing a column or a
  signature.
- Bundles, digital goods and categories aren't in this version.
- `make` writes about seven statements per variant, in one transaction: a product with 2048
  variants takes a while.
- A hold's `Hold` value is a snapshot: its fields don't follow a sweep or another server's change,
  though `release()` and `commit()` read the hold as it is.
- **The package doesn't authorize.** Your app decides who may hold, adjust or commit: find a
  customer's holds with `cart.holds()` rather than `Hold::find(id)` from a request, check a variant
  id from a request is one they may buy, and rate-limit holds, as a hold keeps stock from everyone
  else for its time.
- The catalogue's checks run in `make` and `add_value`. A model `update()` of a product or variant
  is checked by the tables only.

## Many servers at once

```rust,no_run
# use laravel_inventory::prelude::*;
# #[laravel::model::model] pub struct Cart { pub id: u64 }
# impl HoldsStock for Cart {}
# async fn example(variant: Variant, one: Cart, two: Cart) -> laravel::Result<()> {
// 5 on hand, and two servers hold 3 at once: one does, the other gets NotEnoughStock
let (first, second) = tokio::join!(
    one.hold(&variant, 3),
    two.hold(&variant, 3),
);
# Ok(()) }
```

- Each change locks the stock row first (rows in id order), then its holds, writes its movement
  and moves the totals in one transaction, tried again on a deadlock. Inside a transaction of
  yours, it's a savepoint of it.
- A hold ends once: a conditional `UPDATE .. WHERE status = 'active'` under the row's lock, so a
  release, an expiry and a commit racing on one hold have one winner.
- `tests/distributed.rs` runs ten servers selling the same variants at once, on SQLite, PostgreSQL
  and MySQL: holds, re-holds, transfers, commits, expiries, restocks and damage. Afterwards each
  variant's movements replay to its totals, no variant went below zero available, and each hold
  has exactly the movements and events of how it ended.

## Testing the crate

`cargo test --all-features --features laravel/database-sqlite` runs everything on SQLite.
[docs/api.md](docs/api.md#testing-the-crate) says how to run it on PostgreSQL and MySQL, as CI
does.

## License

MIT.
