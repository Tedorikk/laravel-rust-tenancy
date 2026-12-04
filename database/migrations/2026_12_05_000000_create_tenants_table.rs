use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.string("id").primary();
            table.string("name").nullable();
            table.string("domain").nullable().unique();
            table.string("database_name").nullable();
            table.json("data").nullable();
            table.timestamps();
        })
        .await
}
