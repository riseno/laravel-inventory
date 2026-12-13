use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("carts", |table| {
            table.id();
            table.timestamps();
        })
        .await
}
