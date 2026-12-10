//! Isolated real SQL migration/settings contract; no model or external calls.
use cortex_api::{
    dal::local::{
        chats::Chats,
        database::{self, Target},
    },
    domain::models::settings::UserChatDefaultsPatch,
};
#[tokio::test]
#[ignore = "requires approved cortex_api_test; owns and removes a unique schema"]
async fn optional_account_model_migration_preserves_legacy_patches_and_owner_scope() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_model_defaults_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            database::options(Target::Test)
                .unwrap()
                .options([("search_path", schema.as_str())]),
        )
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    let chats = Chats { pool: pool.clone() };
    let initial = chats.user_defaults("alice").await.unwrap();
    assert_eq!(initial.model_id, None);
    assert_eq!(initial.effort, "low");
    let set: UserChatDefaultsPatch =
        serde_json::from_value(serde_json::json!({"model_id":"openrouter:openai/gpt-4.1-mini"}))
            .unwrap();
    chats.upsert_user_defaults("alice", &set).await.unwrap();
    let legacy: UserChatDefaultsPatch =
        serde_json::from_value(serde_json::json!({"thinking":true})).unwrap();
    let unchanged = chats.upsert_user_defaults("alice", &legacy).await.unwrap();
    assert!(unchanged.thinking);
    assert_eq!(
        unchanged.model_id.as_deref(),
        Some("openrouter:openai/gpt-4.1-mini")
    );
    assert_eq!(chats.user_defaults("bob").await.unwrap().model_id, None);
    let clear: UserChatDefaultsPatch =
        serde_json::from_value(serde_json::json!({"model_id":null})).unwrap();
    let cleared = chats.upsert_user_defaults("alice", &clear).await.unwrap();
    assert_eq!(cleared.model_id, None);
    assert!(cleared.thinking);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
