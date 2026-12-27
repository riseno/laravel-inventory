# Changelog

## 0.4.0

Released on 2026-12-27.

Laravel Rust 0.7.0 support. 0.3 is for Laravel Rust 0.5.

- Builds on `laravel-rust =0.7.0`, `laravel-currency` 0.4 and, with the `organization` feature,
  `laravel-organization` 0.6. Forced changes: none; the public API is the same as 0.3.0.

## 0.3.0

Released on 2026-12-23.

Laravel Rust 0.5.0 support. 0.2 is for Laravel Rust 0.4.

- Builds on `laravel-rust =0.5.0`, `laravel-currency` 0.3 and, with the `organization` feature,
  `laravel-organization` 0.5. Forced changes: none; the public API is the same as 0.2.1.
- Laravel Rust 0.5 runs a write outside a transaction again after a dropped connection. The
  outbox's lease claim (`attempts + 1`) is the only such write that isn't a plain set: a repeat
  finds the lease taken and skips the row until the lease runs out, so an event publishes up to a
  minute later and `attempts` counts at most one extra. Every stock, hold and catalogue write
  that counts or inserts runs in a transaction.

## 0.2.1

Released on 2026-12-20.

- `owner.commit()` refuses holds the sweep has expired with `HoldExpired`, as it refuses a hold
  past its time before the sweep. It returned `Ok(vec![])`, the answer to a payment sent twice,
  so a payment handler that checked only for an error could mark an order paid with no stock
  taken. With no active hold, the owner's last hold to end decides: `Expired` is `HoldExpired`;
  committed, released or no hold at all is still `Ok(vec![])`.

### Upgrading

- A payment handler that read an empty `Vec` from `commit()` as "the holds ran out", keeping its
  own `paid_at` to tell a replay apart, gets `HoldExpired` after the sweep now: handle it as
  before the sweep, by holding again and committing, or by refusing the payment. An empty `Vec`
  means only that nothing was left to sell, such as a payment sent twice.

## 0.2.0

2026-12-20

Laravel Rust 0.4.0 support. 0.1 is for Laravel Rust 0.3.

- Builds on `laravel-rust =0.4.0`, `laravel-currency` 0.2 and, with the `organization` feature,
  `laravel-organization` 0.3. Forced changes: none; the public API is the same as 0.1.
- `Inbox::once` refuses a `consumer` over 128 characters or an `event_id` over 26 with
  `Error::Invalid`. It writes the mark with `insert_or_ignore`, which on MySQL cuts a string past
  its column and then skips the work as a repeat (a Laravel Rust 0.4.0 bug). The stock row's
  `insert_or_ignore` takes only numbers and defaults, so it needs no check.
- The README installs from crates.io (it still named a git commit).
- The package has no remember-me login or `RequestGuard`.

## 0.1.0

2026-12-14

Products, options, variants and stock for Laravel Rust. Holds never oversell across servers and
expire by the database clock, every stock change is a row in an append-only movement log, and stock
events go through an outbox.

- Catalogue: `Product::make` with options, generated variants (at most 2048), prices, weights in
  grams, sizes in millimetres, `add_value`, `activate`, `archive` and `draft`, and the lookups by
  handle, SKU and values. A repeated title gets a suffixed handle (`tee-2`).
- Stock, from the owner: `cart.hold(&variant, n)` that sets a quantity and expires by the database
  clock (15 minutes by default), `hold_of`, `transfer_holds_to`, `commit` at payment, `release` (or
  `.only(&variant)`), and the `inventory:sweep` command every minute.
- Adjustments: `restock`, `correct`, `damage`, `returned` and `Inventory::settings`, each change in
  an append-only movement log, with idempotency keys.
- Events through a transactional outbox, at least once: `StockHeld`, `StockReleased`,
  `StockCommitted`, `StockAdjusted` and `LowStock`, with `Inbox::once` for listeners.
- Safe across servers: a CHECK on the stock row, locks in a fixed order and one winner per hold, run
  by `tests/distributed.rs` with ten servers on SQLite, PostgreSQL and MySQL.
- Testing helpers: `testing::variant`, `expire`, `low_stock`, `assert_available`, `assert_held` and
  `assert_moved`.
- The `organization` feature: a catalogue per laravel-organization organization, and
  `NotInOrganization` (404) for another's variant while one is current or a guest's hold names the
  shop with `.in_organization(&shop)`. `Product` and `Variant` are laravel-organization's
  `BelongsToTenant`, for `Variant::scoped().find(id)`, the `Scoped<Variant>` route extractor and
  `without_organization_scope()`; plain `find` and the default route binding aren't scoped.
- Limits from a security review: quantities at most 1,000,000,000, holds at most 30 days,
  `HoldMoved` for a hold a `transfer_holds_to` moved since it was read, `KeyReused` for a key with other
  details, catalogue names that fit their columns, no negative prices or sizes, and a sweep that
  logs and skips a stock row it can't expire.
- Not in this version: multiple locations, bundles, digital goods and categories. Mass updates skip
  the model hooks and the movement log.
