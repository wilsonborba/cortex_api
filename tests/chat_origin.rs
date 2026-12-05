use std::borrow::Cow;

use cortex_api::{
    dal::local::database::{self, Target},
    domain::models::{chat_session::NewChat, storage::ChatOrigin},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

async fn insert_chat(pool: &PgPool, id: Uuid, owner: &str, app: &str) {
    sqlx::query("INSERT INTO chats(session_id,app_id,user_id,title,is_pinned,created_at,updated_at,persona_id,model_id) VALUES($1,$2,$3,'fixture',false,now(),now(),NULL,'cortex-t0')")
        .bind(id).bind(app).bind(owner).execute(pool).await.unwrap();
}

async fn insert_output(pool: &PgPool, session: Uuid) -> Uuid {
    let input = Uuid::now_v7();
    let output = Uuid::now_v7();
    sqlx::query("INSERT INTO chat_inputs(input_id,session_id,text,needs_web,web_mode,use_memory,memory_topic,thinking,created_at,model_id) VALUES($1,$2,'fixture',false,'fast',false,NULL,false,now(),'cortex-t0')")
        .bind(input).bind(session).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO chat_outputs(output_id,input_id,session_id,status,text,created_at) VALUES($1,$2,$3,'done','fixture',now())")
        .bind(output).bind(input).bind(session).execute(pool).await.unwrap();
    output
}

async fn stored_origin(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar::<_, String>("SELECT chat_origin::text FROM chats WHERE session_id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn new_chat_origin_is_backwards_compatible_and_explicit() {
    let web: NewChat = serde_json::from_value(serde_json::json!({"app_id":"cortex"})).unwrap();
    assert_eq!(web.chat_origin, ChatOrigin::Web);
    let cli: NewChat =
        serde_json::from_value(serde_json::json!({"app_id":"cortex","chat_origin":"cli"})).unwrap();
    assert_eq!(cli.chat_origin, ChatOrigin::Cli);
    assert!(
        serde_json::from_value::<NewChat>(
            serde_json::json!({"app_id":"cortex","chat_origin":"remote"})
        )
        .is_err()
    );
}

#[tokio::test]
#[ignore = "requires cortex_api_test; uses a unique temporary schema"]
async fn migration_backfills_only_owned_typed_cli_child_bindings() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_chat_origin_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = database::options(Target::Test)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();

    let all = sqlx::migrate!();
    let mut before_origin = sqlx::migrate::Migrator::DEFAULT;
    before_origin.migrations = Cow::Owned(
        all.iter()
            .filter(|migration| migration.version < 15)
            .cloned()
            .collect(),
    );
    before_origin.ignore_missing = true;
    before_origin.run(&pool).await.unwrap();

    let owner = "origin-owner";
    let child = Uuid::now_v7();
    let parent = Uuid::now_v7();
    let action_chat = Uuid::now_v7();
    let cross_owner_child = Uuid::now_v7();
    let legacy = Uuid::now_v7();
    for (id, user, app) in [
        (child, owner, "cortex"),
        (parent, owner, "cortex"),
        (action_chat, owner, "cortex"),
        (cross_owner_child, "different-owner", "cortex"),
        (legacy, owner, "cortex"),
    ] {
        insert_chat(&pool, id, user, app).await;
    }
    let parent_output = insert_output(&pool, parent).await;
    let child_output = insert_output(&pool, child).await;
    let action_output = insert_output(&pool, action_chat).await;
    let remote_session = Uuid::now_v7();
    sqlx::query("INSERT INTO remote_cli_sessions(session_id,owner_user,device_name,platform,last_seen_at,created_at) VALUES($1,$2,'fixture','test',now(),now())")
        .bind(remote_session).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO remote_cli_children(session_id,child_id,parent_run_id,parent_chat_session_id,parent_output_id,parent_call_id,child_chat_session_id,child_output_id,role,task,budget_tokens,depth,status,created_at,updated_at) VALUES($1,$2,'run-fixture',$3,$4,$5,$6,$7,'assistant','child task',128,1,'completed',now(),now())")
        .bind(remote_session).bind(Uuid::now_v7()).bind(parent).bind(parent_output).bind(Uuid::now_v7()).bind(child).bind(child_output).execute(&pool).await.unwrap();
    let foreign_session = Uuid::now_v7();
    sqlx::query("INSERT INTO remote_cli_sessions(session_id,owner_user,device_name,platform,last_seen_at,created_at) VALUES($1,'other-owner','fixture','test',now(),now())")
        .bind(foreign_session).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO remote_cli_children(session_id,child_id,parent_run_id,child_chat_session_id,child_output_id,role,task,budget_tokens,depth,status,created_at,updated_at) VALUES($1,$2,'run-cross-owner',$3,$4,'assistant','child task',128,1,'completed',now(),now())")
        .bind(foreign_session).bind(Uuid::now_v7()).bind(cross_owner_child).bind(insert_output(&pool, cross_owner_child).await).execute(&pool).await.unwrap();
    // An output action proves remote use of this chat, not CLI origin.
    sqlx::query("INSERT INTO remote_cli_output_actions(session_id,action_id,chat_session_id,output_id,call_id,tool_name,action_kind,action_digest,display_text,expires_at,created_at) VALUES($1,$2,$3,$4,$5,'run_command','command',$6,'fixture',now()+interval '1 minute',now())")
        .bind(remote_session).bind(Uuid::now_v7()).bind(action_chat).bind(action_output).bind(Uuid::now_v7()).bind("a".repeat(64)).execute(&pool).await.unwrap();
    // A terminal event identifies an output touched through remote control,
    // not who created its parent chat; it is intentionally not backfill proof.
    sqlx::query("INSERT INTO remote_cli_events(session_id,seq,kind,turn_id,status,created_at) VALUES($1,1,'turn_end',$2,'complete',now())")
        .bind(remote_session).bind(action_output.to_string()).execute(&pool).await.unwrap();

    all.run(&pool).await.unwrap();
    assert_eq!(stored_origin(&pool, child).await, "cli");
    assert_eq!(stored_origin(&pool, parent).await, "web");
    assert_eq!(stored_origin(&pool, action_chat).await, "web");
    assert_eq!(stored_origin(&pool, cross_owner_child).await, "web");
    assert_eq!(stored_origin(&pool, legacy).await, "web");

    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}
