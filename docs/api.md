# laravel-inventory reference

Every public type, method, error, event, setting, command and table. The [README](../README.md)
is the guide; this is the lookup.

- [Setup](#setup)
- [Catalogue](#catalogue)
- [Holds](#holds)
- [Adjustments](#adjustments)
- [Models](#models)
- [Events](#events)
- [Commands](#commands)
- [Organizations](#organizations)
- [Testing your app](#testing-your-app)
- [Errors](#errors)
- [Tables and settings](#tables-and-settings)
- [Testing the crate](#testing-the-crate)

`use laravel_inventory::prelude::*;` brings in `Error`, `Hold`, `HoldStatus`, `HoldsStock`,
`Inventory`, `InventoryError`, `InventoryServiceProvider`, `Movement`, `MovementReason`,
`OptionValue`, `Product`, `ProductOption`, `ProductStatus`, `Stock`, `StockLevel` and `Variant`,
with `laravel::time::ToSpan` (for `30.minutes()`) and laravel-currency's `Currency`, `Money`,
`Prices` and `Rounding`. The events, `Inbox`, `Outbox`, `InventoryConfig` and `PendingProduct` are
at the crate root.

## Setup

| Item | Does |
| --- | --- |
| `InventoryServiceProvider::new()` | Registers the migrations, the `inventory:sweep` command and its every-minute schedule, a one-second outbox tick (`serve` runs it on every server), and JSON rendering of refusals. |
| `impl HoldsStock for Cart {}` | Lets a model own holds. Its key must be `u64` or `i64` (`OwnerKey` is sealed). |
| `owner.holds()` | `db::Builder<Hold>` of the owner's `Active` holds, including any past their time the sweep hasn't reached. |
| `InventoryConfig { hold_for }` | The settings, read at boot. See [Tables and settings](#tables-and-settings). |

## Catalogue

| Item | Does |
| --- | --- |
| `Product::make(title)` | A `PendingProduct`. Await it, or call `.save()`. One transaction. |
| `.handle(h)` | The handle, unique per organization. Default: the title's slug, then `-2`, `-3`… when it's taken, even by two servers at once. A `.handle(h)` that's taken is `HandleTaken`. |
| `.description(text)` | The description. |
| `.price(Money)` / `.prices(Prices)` | The price of every variant, in one currency or several. Required. |
| `.compare_at(Money)` | The "was" price, kept as a JSON price list. |
| `.option(name, values)` | An option and its values. Variants are every mix, one value per option, in option order. |
| `.sku(prefix)` | SKUs from the prefix and the values (`TS-S-RED`). A product with one variant takes the prefix itself. |
| `.weight_grams(n)` | Weight in whole grams. |
| `.dimensions_mm(l, w, h)` | Size in whole millimetres. |
| `.stock(n)` | `n` on hand for each variant, as a `Restock` movement. Default 0. |
| `.tracked(bool)` | `false`: never runs out. Default `true`. |
| `.allow_backorder(bool)` | Sell past zero. Default `false`. |
| `.low_stock_at(n)` | The `LowStock` threshold. Default none. |
| `.active()` | The product and its variants are `Active`. Default `Draft`. |
| `product.activate()` | Puts the product on sale, with its `Draft` variants. An `Archived` variant stays off sale. |
| `product.archive()` | Takes it off sale for good, keeping its variants and their history. |
| `product.draft()` | Takes it off sale while it's being written. |
| `product.variant([values])` | `Option<Variant>`: the variant with these values, in option order. |
| `product.add_value(option, value)` | Adds a value to an option and returns the new variants, priced as the first, with none on hand. |
| `Product::find_by_handle(h)` | `Option<Product>` in the current organization. |
| `Product::active()` | `db::Builder<Product>` of `Active` products in the current organization. |
| `Variant::find_by_sku(sku)` | `Option<Variant>` in the current organization. |
| `variant.on_sale()` | `true` when the variant and its product are `Active`. |
| `variant.stock()` | The variant's `Stock`. |
| `variant.movements()` | `db::Builder<Movement>`, the variant's log, newest first. |

`Stock { on_hand, held, available, tracked, allow_backorder, low_stock_at }` is a `Serialize`
snapshot.
`available` is `on_hand - held`. `stock.can_hold(n)` is `true` when `n` could be held (always when
not tracked or backorders are allowed), and `stock.in_stock()` when `available > 0`.

A product has at most 2048 variants, and `make` writes about seven statements per variant.

`make` and `add_value` refuse with `Invalid`, before anything is written: more than 12 options; a
title, handle, option name, value or variant title (its values joined by ` / `) over 255
characters; a SKU over 64; a price, `compare_at`, weight or dimension below 0; and a `stock` or
`low_stock_at` over 1,000,000,000. A model `update()` of a product or variant isn't checked.

Plain `Product::find`, `Variant::find`, `query()` and the default route binding aren't scoped to
the organization: see [Organizations](#organizations) for the scoped ones.

## Holds

| Item | Does |
| --- | --- |
| `owner.hold(&variant, n)` | A `PendingHold`, of 1 to 1,000,000,000. Await it for the `Hold`. A hold of 0 is `Invalid`: release the line instead. |
| `.expires_in(span)` | How long, from 1 second to 30 days. Default `hold_for` (15 minutes). The time is the database's clock. |
| `.in_organization(&org)` | With the `organization` feature: hold only an `org` variant, checked as the current organization is. For a storefront's guest. |
| `owner.hold_of(&variant)` | `Option<Hold>`, the owner's active hold of the variant. |
| `owner.release()` | A `PendingRelease` of all the owner's active holds. Await it for the `Vec<Hold>` released. |
| `.only(&variant)` | Only the hold of that variant, such as a line taken out of a cart. |
| `owner.commit()` | Sells all the owner's active holds: `on_hand` and `held` both drop. All or none. Returns the `Vec<Hold>`. |
| `owner.transfer_holds_to(&to)` | A `PendingTransfer`. Moves the owner's active holds to `to`, merging the same variant by adding quantities. Await it for the `Vec<Hold>`. |
| `.expires_in(span)` | The new time for the moved holds, from 1 second to 30 days. |
| `Inventory::sweep()` | Expires the holds past their time. Returns how many (`u64`). A stock row it can't expire is logged at `error` with its `stock_level_id` and skipped. |
| `hold.release()` | Releases one hold. `HoldMoved` when a `transfer_holds_to` moved it since it was read. |
| `hold.commit()` | Sells one hold. `HoldMoved` when a `transfer_holds_to` moved it since it was read. |
| `hold.owner::<M>()` | `Option<M>`, the owner. |

A hold **sets** what the owner keeps of a variant, rather than adding to it, and starts the time
again.

A hold past its time is `Expired` before the sweep runs: `hold` and `transfer_holds_to` expire it
first, and `commit` refuses it with `HoldExpired`. After the sweep, `owner.commit()` with no
active hold is `HoldExpired` too when the owner's last hold to end is `Expired`.

`release()`, `commit()` and `transfer_holds_to()` are safe to replay: a second call finds nothing
left to move or sell and returns `Ok(vec![])`. `.key(..)` is for adjustments only.

**A moved hold is the new owner's.** It keeps its id, and the cart's old `Hold` value is refused
with `HoldMoved` by `release()` and `commit()`, leaving the order's hold as it is. Use what
`transfer_holds_to` returned, or re-read the holds (`order.holds()`).

**Merges.** When `transfer_holds_to` merges a cart's hold into one the order has, the cart's hold is marked
`Released` with no movement. If the two holds' `counted` flags differ, it writes one `Hold`
movement of `(to.counted - from.counted) * from.quantity`.

An untracked variant never runs out: its holds are `counted: false` and change no stock. Holding
again sets `counted` from the stock row's `tracked` as it is then, taking or giving back the
difference.

## Adjustments

| Item | Does |
| --- | --- |
| `Inventory::restock(&variant, n)` | Adds `n` on hand (`Restock`). |
| `Inventory::correct(&variant, count)` | Sets on hand to `count` (`Correct`). A count it has already still logs a movement of 0. |
| `Inventory::damage(&variant, n)` | Removes `n` on hand (`Damage`). |
| `Inventory::returned(&variant, n)` | Adds `n` on hand (`Return`). |
| `.because(note)` | The movement's note. |
| `.reference(&model)` | The model the movement came from, an order or a purchase order: any `&impl Model<Key: OwnerKey>`, a model with a `u64` or `i64` key. |
| `.key(key)` | Makes it once per variant: a second call with the key returns the first `Movement`, with no event. Another reason or quantity with the key is `KeyReused`. 1 to 128 characters. |
| `Inventory::settings(&variant)` | A `PendingSettings`. Await it for the `Stock`. |
| `.tracked(bool)`, `.allow_backorder(bool)` | The settings. |
| `.low_stock_at(n)` | `5` or `None`, at most 1,000,000,000. |

Each adjustment awaits to its `Movement`. A quantity or count is 1 (0 for `correct`) to
1,000,000,000. One that would leave on hand under held is `BelowHeld`, unless backorders are
allowed. `settings` writes no movement and records no event.

## Models

| Model | Key fields |
| --- | --- |
| `Product` | `id`, `organization_id`, `handle`, `title`, `description`, `status`, `options`, `variants` |
| `ProductOption` | `id`, `product_id`, `name`, `position`, `values` |
| `OptionValue` | `id`, `option_id`, `value`, `position` |
| `Variant` | `id`, `organization_id`, `product_id`, `sku`, `title`, `signature`, `position`, `price`, `compare_at`, `weight_grams`, `length_mm`, `width_mm`, `height_mm`, `status`, `values` |
| `StockLevel` | `id`, `variant_id`, `location_id` (0), `on_hand`, `held`, `tracked`, `allow_backorder`, `low_stock_at` |
| `Hold` | `id`, `variant_id`, `stock_level_id`, `owner_type`, `owner_id`, `quantity`, `status`, `counted`, `expires_at` |
| `Movement` | `id`, `stock_level_id`, `variant_id`, `reason`, `on_hand_change`, `held_change`, `on_hand_after`, `held_after`, `hold_id`, `reference_type`, `reference_id`, `note`, `idempotency_key` |

| Enum | Values |
| --- | --- |
| `ProductStatus` | `Draft` (default), `Active`, `Archived`. One status for products and variants. |
| `HoldStatus` | `Active`, `Released`, `Expired`, `Committed` |
| `MovementReason` | `Hold`, `Release`, `Expire`, `Commit`, `Restock`, `Correct`, `Damage`, `Return` |

A `StockLevel` refuses a change to `on_hand` or `held` through the model, a `Hold` refuses a
create or change and the delete of an `Active` one, and a `Movement` refuses any change or delete. **Mass updates skip the hooks**: `StockLevel::query().update(..)` and
`db::table(..)` change stock without a movement or an event. The table's CHECK still refuses an
oversell. Deleting a variant deletes its stock rows, holds and movements: archive it instead.

## Events

Each is `#[non_exhaustive]` with an `id` (a ULID). They implement `InventoryEvent`.

| Event | Fields | When |
| --- | --- | --- |
| `StockHeld` | `hold_id`, `variant_id`, `quantity`, ... | A hold is made or changed. |
| `StockReleased` | `reason`, ... | A hold is released or expires. |
| `StockCommitted` | `hold_id`, `variant_id`, `quantity`, ... | A hold is sold. |
| `StockAdjusted` | `movement_id`, `variant_id`, `reason`, `change`, `on_hand` | An adjustment. |
| `LowStock` | `variant_id`, `available`, `threshold` | Available falls to or below `low_stock_at` from above it. Not again until it rises above. |

Events are written to `inventory_outbox` in the transaction that made the change and published by
a one-second tick that `serve` runs on every server: **at least once**. A `#[listener(queued)]` then
waits in the queue until a `queue:work` runs it. `Outbox::publish()` publishes now, and `Outbox::pending()`
counts what's waiting. `Inbox::once(consumer, event_id, work)` runs `work` once per consumer and
event, and is how a listener marked `#[listener(queued)]` survives a second delivery.

## Commands

| Command | Does |
| --- | --- |
| `inventory:sweep` | Expires holds past their time (`Inventory::sweep`). Prints `Expired 1 hold.` or `Expired N holds.` as a status line on stderr (read it in a test with `assert_error_output_contains`). Scheduled every minute. |

## Organizations

With the `organization` feature, `organization_id` is the current organization's id when a product
or variant is made (0 outside one). `Product::find_by_handle`, `Product::active` and
`Variant::find_by_sku` look only in the current one. Product and Variant are laravel-organization's
`BelongsToTenant`: `Variant::scoped().find(id)` and the `Scoped<Variant>` route extractor find only
the current organization's (another's is `None`, or a 404), and
`Variant::without_organization_scope()` reads every organization's. Plain `Product::find`,
`Variant::find`, `query()` and the default route binding (a `Variant` handler argument) aren't
scoped: laravel-rust 0.4's `#[model]` makes them with no scope. With no organization current,
`scoped()` finds nothing, as laravel-organization's scope does. Handles and SKUs are unique per organization. Stock rows, holds and movements
follow their variant. Use `organization.execute(|| ..)` outside a request.

When an organization is current, `owner.hold`, the adjustments, `Inventory::settings`,
`product.add_value`, `activate`, `archive` and `draft` refuse another organization's variant or
product with `NotInOrganization` (404). With none current, they take any: a storefront's guest
holds with `.in_organization(&shop)`, which checks the shop's as the current one is.

## Testing your app

`laravel_inventory::testing`:

| Function | Does |
| --- | --- |
| `variant(stock).await` | An `Active` one-variant product with `stock` on hand. |
| `expire(&hold).await` | Makes an active hold run out now, for the next sweep. Waiting can't: PostgreSQL's clock stands still in a `#[laravel::test]`'s transaction. |
| `low_stock(variant_id, available, threshold)` | A `LowStock` with a new id, to `laravel::event::dispatch` in a listener's test. |
| `assert_available(&variant, n).await` | Panics unless `available` is `n`. |
| `assert_held(&variant, n).await` | Panics unless `held` is `n`. |
| `assert_moved(&variant, reason, change).await` | Panics unless the newest movement with that reason changed `held` (`Hold`, `Release`, `Expire`) or `on_hand` (the rest) by `change`. |

## Errors

`laravel_inventory::Error` is `#[non_exhaustive]`. `Error::from_laravel(&error)` finds it in a
`laravel::Error`, `.message()` is the plain text for a customer and `.code()` the machine name.
The `InventoryError` trait puts an `is_*()` check on `laravel::Error` for each. A JSON request
gets `{"message": .., "error": code, ..fields}`.

| Error (`is_*`) | Fields | HTTP | What to do |
| --- | --- | --- | --- |
| `NotEnoughStock` (`not_enough_stock`) | `variant_id`, `available`, `requested` | 409 | Tell the customer, offer `available`. |
| `NotForSale` (`not_for_sale`) | `variant_id` | 409 | Remove the line: the variant or its product isn't `Active`. |
| `NotInOrganization` (`not_in_organization`) | `product_id` | 404 | The variant or product is another organization's: load the current one's, with `Variant::scoped()` or `Scoped<Variant>`. |
| `HoldNotActive` (`hold_not_active`) | `hold_id`, `status` | 409 | The hold ended: hold again. |
| `HoldExpired` (`hold_expired`) | `hold_id` | 409 | Hold again, then commit. |
| `HoldMoved` (`hold_moved`) | `hold_id` | 409 | A `transfer_holds_to` moved it since it was read: re-read the new owner's holds. |
| `BelowHeld` (`below_held`) | `variant_id`, `held`, `on_hand_after` (what the adjustment would leave) | 409 | Release holds first, or allow backorders. |
| `KeyReused` (`key_reused`) | `key` | 409 | The key made another adjustment: give each its own key. |
| `HandleTaken` (`handle_taken`) | `handle` | 409 | Pass another `.handle(..)`. A default handle gets a suffix instead. |
| `SkuTaken` (`sku_taken`) | `sku` | 409 | Pick another SKU prefix. |
| `TooManyVariants` (`too_many_variants`) | `variants`, `most` (2048) | 422 | Fewer options or values. |
| `Invalid` (`invalid`) | `message`, the reason for a customer (`A quantity must be 1 or more.`) | 422 | Fix the argument: a zero quantity, one over 1,000,000,000, a missing price, an unknown option. |
| `Config` (`config`) | `setting`, `message` | 500 | Fix the setting. |
| `Money` (`money`) | laravel-currency's | 422 | A price the currency can't hold. |

## Tables and settings

| Setting | Env | Default | Does |
| --- | --- | --- | --- |
| `InventoryConfig::hold_for` | `INVENTORY_HOLD_MINUTES` | 15 | How long a hold lasts when it doesn't say. Under a minute or over 30 days (43200) fails at boot (`Config`). |

| Table | Holds | Constraints |
| --- | --- | --- |
| `inventory_products` | `Product` | unique `(organization_id, handle)` |
| `inventory_product_options` | `ProductOption` | |
| `inventory_option_values` | `OptionValue` | |
| `inventory_variants` | `Variant` | unique `(organization_id, sku)`, unique `(product_id, signature)` |
| `inventory_variant_values` | variant ↔ value pivot | |
| `inventory_stock_levels` | `StockLevel` | unique `(variant_id, location_id)`; `CHECK (held >= 0 AND (allow_backorder OR on_hand >= held))` |
| `inventory_holds` | `Hold` | unique `active_key`; `CHECK (quantity > 0)` |
| `inventory_movements` | `Movement` | unique `(stock_level_id, idempotency_key)` |
| `inventory_outbox` | unpublished events | |
| `inventory_inbox` | events a consumer has handled | |

Times are the database's clock. There are no multiple locations yet: every stock row has
`location_id = 0`. Bundles, digital goods and categories aren't in this version.

## Testing the crate

```sh
# SQLite, everything
cargo test --all-features --features laravel/database-sqlite

# PostgreSQL 16
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/inventory \
  cargo test --all-features --features laravel/database-postgres --lib --tests

# MySQL 8.4
TEST_DATABASE_URL=mysql://root:password@127.0.0.1:3306/inventory \
  cargo test --all-features --features laravel/database-mysql --lib --tests
```

`laravel-rust-database` builds only with a database feature, so every cargo command needs one.
`tests/distributed.rs` runs ten servers on one database; add `-- --nocapture` for its counts. CI
runs the SQLite tests, clippy with `-D warnings` on default, all and no default features, the docs
build, and the PostgreSQL and MySQL jobs above.
