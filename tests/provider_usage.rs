use cortex_api::{
    core::config::Config,
    dal::local::{
        chats::Chats,
        database::{self, Target},
        provider_usage::ProviderUsage,
    },
    domain::{
        models::{
            chat_session::NewChat,
            identity::Caller,
            run_record::{ModelCall, RunCounts, RunMode, RunRecord, WebMode},
        },
        services::chat_session,
    },
};
#[tokio::test]
#[ignore = "requires approved cortex_api_test; creates and drops its own schema"]
async fn provider_identity_cost_and_scope_are_relational_and_cascade_with_owned_chat() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_provider_usage_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = database::options(Target::Test)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    let actor = Caller {
        app_id: "cortex".into(),
        user_id: Some("provider-fixture-owner".into()),
        is_admin: false,
    };
    let now = chrono::Utc::now();
    let body:NewChat=serde_json::from_value(serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"Synthetic provider measurement"})).unwrap();
    let mut prepared =
        chat_session::new_permanent(&Config::default(), &actor, body, &[], now).unwrap();
    prepared.input.model_id = "openrouter:fixture/model".into();
    prepared.new_chat.as_mut().unwrap().model_id = prepared.input.model_id.clone();
    let repo = Chats { pool: pool.clone() };
    repo.save_accepted(&prepared).await.unwrap();
    assert_eq!(
        repo.chat(&actor.storage_scope(), prepared.input.session_id)
            .await
            .unwrap()
            .unwrap()
            .model_id,
        "openrouter:fixture/model"
    );
    let call = |cost| ModelCall {
        provider_cost_nanodollars: cost,
        images: None,
        audio: None,
        role: "answer".into(),
        model: "openrouter:fixture/model".into(),
        input_tokens: 10,
        output_tokens: 4,
        time_to_first_token_ms: None,
        total_ms: 10,
        started_at: now,
        finished_at: now,
    };
    let record = RunRecord {
        session_id: prepared.input.session_id,
        output_id: prepared.output.output_id,
        app_id: "cortex".into(),
        user_id: actor.user_id.clone().unwrap(),
        created_at: now,
        mode: RunMode {
            web_mode: WebMode::Fast,
            thinking: false,
        },
        total_ms: 30,
        stages: vec![],
        calls: vec![call(Some(1234)), call(Some(0)), call(None)],
        counts: RunCounts {
            pages_read: 0,
            chunks_used: 0,
            files: 0,
            file_pages: 0,
            audio_seconds: 0.0,
        },
    };
    let usage = ProviderUsage { pool: pool.clone() };
    usage.save(&record).await.unwrap();
    let document = serde_json::to_value(&record).unwrap();
    assert!(
        document["calls"][0]
            .get("provider_cost_nanodollars")
            .is_none()
    );
    let mut recovered: RunRecord = serde_json::from_value(document).unwrap();
    assert!(recovered.calls[0].provider_cost_nanodollars.is_none());
    usage
        .enrich(std::slice::from_mut(&mut recovered))
        .await
        .unwrap();
    assert_eq!(recovered.calls[0].provider_cost_nanodollars, Some(1234));
    assert_eq!(recovered.calls[1].provider_cost_nanodollars, Some(0));
    assert_eq!(recovered.calls[2].provider_cost_nanodollars, None);
    let mut forged = record.clone();
    forged.user_id = "other".into();
    assert!(usage.save(&forged).await.is_err());
    let mut stale =
        serde_json::from_value::<RunRecord>(serde_json::to_value(&record).unwrap()).unwrap();
    stale.calls[0].input_tokens += 1;
    usage
        .enrich(std::slice::from_mut(&mut stale))
        .await
        .unwrap();
    assert!(stale.calls[0].provider_cost_nanodollars.is_none());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM provider_call_usage")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 3);
    sqlx::query("DELETE FROM chats WHERE session_id=$1")
        .bind(record.session_id)
        .execute(&pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM provider_call_usage")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}
