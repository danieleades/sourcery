//! Creating the tables, with `sqlx`'s migrator.

use sqlx::{
    PgPool, SqlSafeStr,
    migrate::{Migration, MigrationType, Migrator},
};

/// Run the migrations that haven't been yet. The first one is version 1.
///
/// `table` records which ones have run. It must not be `sqlx`'s default, which
/// the application may use for its own migrations.
pub async fn run(
    pool: &PgPool,
    table: &'static str,
    migrations: &[&'static str],
) -> Result<(), sqlx::Error> {
    let migrations = (1..)
        .zip(migrations)
        .map(|(version, sql)| {
            Migration::new(
                version,
                "sourcery".into(),
                MigrationType::Simple,
                sql.into_sql_str(),
                false,
            )
        })
        .collect();
    let mut migrator = Migrator::with_migrations(migrations);
    migrator.dangerous_set_table_name(table);

    // The migrator keeps its lock if it fails. Closing the connection releases
    // it, or else the next attempt would wait for ever.
    let pool = pool
        .options()
        .clone()
        .min_connections(0)
        .max_connections(1)
        .connect_lazy_with((*pool.connect_options()).clone());
    let result = migrator.run(&pool).await;
    pool.close().await;
    Ok(result?)
}
