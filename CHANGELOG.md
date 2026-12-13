# Changelog

## 0.1.0

Not released yet. The release workflow looks for this heading, so it stays `## 0.1.0`.

- Catalogue: `Product::make` with options, generated variants (at most 2048), prices, weights in
  grams, sizes in millimetres, `add_value`, and the lookups by handle, SKU and values.
- Stock: holds that set a quantity and expire by the database clock (15 minutes by default),
  `transfer`, `commit` at payment, `release`, and the `inventory:sweep` command every minute.
- Adjustments: `restock`, `correct`, `damage`, `returned` and `set`, each in an append-only movement
  log, with idempotency keys.
- Events through a transactional outbox, at least once: `StockHeld`, `StockReleased`,
  `StockCommitted`, `StockAdjusted` and `LowStock`, with `Inbox::once` for listeners.
- Safe across servers: a CHECK on the stock row, locks in a fixed order and one winner per hold, run
  by `tests/distributed.rs` with ten servers on SQLite, PostgreSQL and MySQL.
- Testing helpers: `testing::variant`, `assert_available`, `assert_held` and `assert_moved`.
- The `organization` feature: a catalogue per laravel-organization organization, and
  `NotInOrganization` (404) for another's variant while one is current.
- Limits from a security review: quantities at most 1,000,000,000, holds at most 30 days,
  `HoldMoved` for a hold a `transfer` moved since it was read, `KeyReused` for a key with other
  details, catalogue names that fit their columns, no negative prices or sizes, and a sweep that
  logs and skips a stock row it can't expire.
- Not in this version: multiple locations, bundles, digital goods and categories. Mass updates skip
  the model hooks and the movement log.
