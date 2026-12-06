use cortex_api::dal::{
    local::{
        android_releases::AndroidReleaseStore,
        database::{self, Target},
        remote_documents::RemoteDocuments,
    },
    remote::runs::RunDatabase,
};
use sqlx::migrate::Migrator;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let (target, docs_db) = match std::env::args().nth(1).as_deref() {
        Some("test") => (Target::Test, RunDatabase::Test),
        Some("cortex") => (Target::Primary, RunDatabase::Primary),
        _ => return Err("Use migrate test or migrate cortex".into()),
    };
    let prepare_only = match std::env::args().nth(2).as_deref() {
        None => false,
        Some("--prepare") => true,
        _ => return Err("Unknown migration option".into()),
    };
    let pool = database::connect(target).await?;
    let all = sqlx::migrate!();
    let has_registry: bool =
        sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
            .fetch_one(&pool)
            .await?;
    let latest: i64 = if has_registry {
        sqlx::query_scalar("SELECT COALESCE(max(version),0) FROM _sqlx_migrations WHERE success")
            .fetch_one(&pool)
            .await?
    } else {
        0
    };
    if latest < 19 {
        let expand = Migrator {
            migrations: all
                .iter()
                .filter(|m| m.version <= 18)
                .cloned()
                .collect::<Vec<_>>()
                .into(),
            ..Migrator::DEFAULT
        };
        expand.run(&pool).await?;
        let docs = RemoteDocuments::new(docs_db)
            .map_err(|_| "Remote payload database configuration failed")?;
        docs.initialize()
            .await
            .map_err(|_| "Remote payload database unavailable")?;
        let n = docs
            .backfill(&pool)
            .await
            .map_err(|_| "Remote document copy or verification failed; original fields retained")?;
        let total = docs
            .verify_backfill(&pool)
            .await
            .map_err(|_| "Remote document verification failed; original fields retained")?;
        println!("Copied {n} and verified {total} Remote event documents");
        if prepare_only {
            return Ok(());
        }
    }
    all.run(&pool).await?;
    let android_store = AndroidReleaseStore::new(pool.clone(), docs_db)
        .map_err(|_| "Android release store configuration failed")?;
    android_store
        .initialize()
        .await
        .map_err(|_| "Android release database unavailable")?;
    println!("Database migrations passed");
    Ok(())
}
