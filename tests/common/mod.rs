//! A cluster of application instances in one process, sharing one database the way separate
//! servers do: each `Application` has its own connection pool and container, and the database is
//! the only thing they share. Every test gets a database of its own, migrated and committed for
//! real, so concurrent transactions meet as they do in production. The unit tests use it too.
//!
//! The database is SQLite in a file, or the server `TEST_DATABASE_URL` names, as CI's PostgreSQL
//! and MySQL jobs do: each test creates its own database there.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::db;
use laravel::model::model;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_inventory::prelude::*;

laravel::db::migrations!(fn migrations = "tests/migrations");

/// A cart, which holds stock. The key `laravel new` generates is a `u64`, so it has one.
#[model]
pub struct Cart {
    pub id: u64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl HoldsStock for Cart {}

/// Several instances of one application on one database.
pub struct Cluster {
    pub apps: Vec<Application>,
    database: Database,
}

/// Where a test's database lives, to delete it afterwards.
enum Database {
    File(String),
    /// The server's URL and the database's name.
    Server(String, String),
}

impl Cluster {
    /// Run `work` on instance `i`, as a request to that server would.
    pub async fn on<T>(&self, i: usize, work: impl AsyncFnOnce() -> T) -> T {
        self.apps[i % self.apps.len()].scope(work).await
    }

    /// Every result of `work`, run once for each of `n` requests, spread over the servers, all
    /// at once.
    pub async fn race<T: Send + 'static>(
        &self,
        n: usize,
        work: impl Fn(usize) -> Pin<Box<dyn Future<Output = T> + Send>>,
    ) -> Vec<T> {
        let tasks: Vec<_> = (0..n)
            .map(|i| {
                let app = self.apps[i % self.apps.len()].clone();
                let job = work(i);
                tokio::spawn(async move { app.scope(async || job.await).await })
            })
            .collect();
        let mut results = Vec::with_capacity(n);
        for task in tasks {
            results.push(task.await.expect("a request panicked"));
        }
        results
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        match &self.database {
            Database::File(file) => {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{file}{suffix}"));
                }
            }
            // A runtime of its own, as `Drop` can't await, connected to the server's own
            // database, as a database can't be dropped from inside it.
            Database::Server(server, name) => {
                let (server, name) = (server.clone(), name.clone());
                let dropped = std::thread::spawn(move || {
                    let (maintenance, sql) = if server.starts_with("postgres") {
                        (
                            "postgres",
                            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
                        )
                    } else {
                        ("mysql", format!("DROP DATABASE IF EXISTS `{name}`"))
                    };
                    let app = Application::configure()
                        .for_testing(env!("CARGO_MANIFEST_DIR"))
                        .with_env("DATABASE_URL", format!("{server}/{maintenance}"))
                        .create();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime to drop the database");
                    runtime.block_on(app.scope(async || {
                        db::default_connection()?
                            .query(db::AssertSqlSafe(sql))
                            .statement()
                            .await
                    }))
                });
                if let Ok(Err(error)) = dropped.join() {
                    eprintln!("couldn't drop the test database: {error}");
                }
            }
        }
    }
}

static DATABASES: AtomicU64 = AtomicU64::new(0);

/// A new database's URL: a file for SQLite, or a database on `TEST_DATABASE_URL`'s server.
fn new_database() -> (String, Database) {
    let name = format!(
        "inventory_{}_{}",
        std::process::id(),
        DATABASES.fetch_add(1, Ordering::Relaxed)
    );
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => {
            let (server, _) = url
                .rsplit_once('/')
                .expect("TEST_DATABASE_URL names a database");
            (
                format!("{server}/{name}"),
                Database::Server(server.to_owned(), name),
            )
        }
        Err(_) => {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let file = file.to_string_lossy().into_owned();
            (
                format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                Database::File(file),
            )
        }
    }
}

/// `n` instances on a new, migrated database, with the package's provider.
pub async fn cluster(n: usize) -> Cluster {
    let (url, database) = new_database();
    let apps: Vec<Application> = (0..n)
        .map(|_| {
            Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([("DATABASE_URL", url.as_str()), ("DB_MAX_CONNECTIONS", "4")])
                .with_migrations(migrations())
                .with_providers(|providers| {
                    providers.add(InventoryServiceProvider::new());
                })
                .create()
        })
        .collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    Cluster { apps, database }
}

static HANDLES: AtomicU64 = AtomicU64::new(0);

/// A draft product with one variant, priced in USD, with no stock row yet.
pub async fn variant() -> Variant {
    let n = HANDLES.fetch_add(1, Ordering::Relaxed);
    let product = Product::create()
        .handle(format!("shirt-{n}"))
        .title("T-shirt")
        .await
        .unwrap();
    Variant::create()
        .product_id(product.id)
        .title("T-shirt")
        .price(Prices::new(Money::of("19.00", "USD").unwrap()))
        .await
        .unwrap()
}

pub async fn cart() -> Cart {
    Cart::create().await.unwrap()
}

/// The outbox's events named `name`.
pub async fn events<E: serde::de::DeserializeOwned>(name: &str) -> Vec<E> {
    db::table("inventory_outbox")
        .filter(db::col("name").eq(name))
        .pluck::<String>("payload")
        .await
        .unwrap()
        .iter()
        .map(|payload| serde_json::from_str(payload).unwrap())
        .collect()
}

/// The package's error inside a `laravel::Error`, or a panic naming the error that isn't one.
pub fn error(error: &laravel::Error) -> Error {
    Error::from_laravel(error)
        .cloned()
        .unwrap_or_else(|| panic!("not the package's error: {error}"))
}
