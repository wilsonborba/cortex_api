use crate::{
    core::config::Config,
    dal::remote::cache::RedisCache,
    domain::models::{
        cache::CacheKey,
        exchange_memory::Exchange,
        extraction::DocumentFile,
        files::{FileContent, FileMemory},
        memory_graph::GraphError,
        recall::RecalledMemory,
        storage::AppUser,
    },
};
use serde::{Deserialize, Serialize};
#[derive(Clone)]
pub struct Hippocampus {
    client: reqwest::Client,
    base: reqwest::Url,
    workspace: String,
    file_timeout: std::time::Duration,
    /// The memory overview cache: a saved or deleted memory removes the key
    /// of that user (#121).
    overview_cache: Option<RedisCache>,
}
#[derive(Debug, Clone, Copy)]
pub struct HippoUnavailable;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmbeddingBatch {
    pub model: String,
    #[serde(default)]
    pub model_version: String,
    pub dimensions: usize,
    pub embeddings: Vec<Vec<f64>>,
}
#[derive(Deserialize)]
struct EmbedResponse {
    data: EmbeddingBatch,
}
#[derive(Serialize)]
struct ExchangeMemory<'a> {
    workspace_id: &'a str,
    app_id: &'a str,
    /// The user UUID (gateway `x-uuid`), named `user_uuid_id` by Hippocampus.
    #[serde(rename = "user_uuid_id")]
    user_id: Option<&'a str>,
    title: &'a str,
    content: String,
    resources: [ChatResource<'a>; 1],
    tags: Vec<&'a str>,
}
#[derive(Serialize)]
struct ChatResource<'a> {
    resource_type: &'static str,
    source_system: &'static str,
    external_id: String,
    title: &'a str,
    relationship: &'static str,
}
#[derive(Serialize)]
struct Search<'a> {
    workspace_id: &'a str,
    app_id: &'a str,
    /// The user UUID (gateway `x-uuid`), named `user_uuid_id` by Hippocampus.
    #[serde(rename = "user_uuid_id")]
    user_id: Option<&'a str>,
    text: &'a str,
    tags: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    expand: u8,
    limit: usize,
}
#[derive(Deserialize)]
struct SearchResult {
    memory: RecalledMemory,
}
#[derive(Deserialize)]
struct SearchResponse {
    data: Vec<SearchResult>,
}
impl Hippocampus {
    pub async fn search(
        &self,
        scope: &AppUser,
        text: &str,
        topic: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RecalledMemory>, HippoUnavailable> {
        self.search_scoped(scope, text, topic, None, limit).await
    }

    pub async fn search_scoped(
        &self,
        scope: &AppUser,
        text: &str,
        topic: Option<&str>,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RecalledMemory>, HippoUnavailable> {
        let body = Search {
            workspace_id: &self.workspace,
            app_id: &scope.app_id,
            user_id: if scope.user_id.is_empty() {
                None
            } else {
                Some(&scope.user_id)
            },
            text,
            tags: topic.into_iter().collect(),
            session_id: session_id.filter(|s| !s.trim().is_empty()),
            expand: 0,
            limit,
        };
        let url = self
            .base
            .join("api/v1/search")
            .map_err(|_| HippoUnavailable)?;
        let response = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|_| HippoUnavailable)?;
        if !response.status().is_success() {
            return Err(HippoUnavailable);
        }
        let response: SearchResponse = response.json().await.map_err(|_| HippoUnavailable)?;
        // Do not trust a malformed or wrong-scope response, even from a LAN peer.
        if response.data.iter().any(|r| {
            r.memory.workspace_id != self.workspace
                || r.memory.app_id != scope.app_id
                || r.memory.user_id.as_deref() != body.user_id
                || r.memory.id.is_empty()
        }) {
            return Err(HippoUnavailable);
        }
        Ok(response
            .data
            .into_iter()
            .take(limit)
            .map(|r| r.memory)
            .collect())
    }
    pub fn new(config: &Config) -> Result<Self, HippoUnavailable> {
        let base = reqwest::Url::parse(&format!(
            "{}/",
            config.hippocampus_url.trim_end_matches('/')
        ))
        .map_err(|_| HippoUnavailable)?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(HippoUnavailable);
        }
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(config.hippocampus_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| HippoUnavailable)?;
        Ok(Self {
            client,
            base,
            workspace: config.memory_workspace.into(),
            file_timeout: config.hippocampus_file_timeout,
            overview_cache: None,
        })
    }
    pub fn with_overview_cache(mut self, cache: RedisCache) -> Self {
        self.overview_cache = Some(cache);
        self
    }
    /// Removes the cached memory overview of the user after a memory write.
    /// A cache failure only means the old overview lives up to 30 seconds.
    async fn forget_overview(&self, scope: &AppUser) {
        if let Some(cache) = &self.overview_cache {
            let _ = cache
                .remove(&CacheKey::MemoryOverview {
                    app: scope.app_id.clone(),
                    user: scope.user_id.clone(),
                })
                .await;
        }
    }
    pub async fn create_exchange(
        &self,
        scope: &AppUser,
        exchange: &Exchange<'_>,
    ) -> Result<String, HippoUnavailable> {
        let title = exchange.memory_title();
        let body = ExchangeMemory {
            workspace_id: &self.workspace,
            app_id: &scope.app_id,
            user_id: if scope.user_id.is_empty() {
                None
            } else {
                Some(&scope.user_id)
            },
            title: &title,
            content: format!("Input:\n{}\n\nAnswer:\n{}", exchange.input, exchange.output),
            resources: [ChatResource {
                resource_type: "chat",
                source_system: "cortex",
                external_id: exchange.session.to_string(),
                title: exchange.chat_title,
                relationship: "created_in",
            }],
            tags: exchange
                .topic
                .filter(|t| !t.trim().is_empty())
                .into_iter()
                .collect(),
        };
        let url = self
            .base
            .join("api/v1/memories")
            .map_err(|_| HippoUnavailable)?;
        let response = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|_| HippoUnavailable)?;
        if !response.status().is_success() {
            return Err(HippoUnavailable);
        }
        self.forget_overview(scope).await;
        let value: serde_json::Value = response.json().await.map_err(|_| HippoUnavailable)?;
        value["data"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(HippoUnavailable)
    }
    /// Metadata for file references already linked to an authorized prompt.
    /// Scope comes from the authenticated session. No file contents are read.
    pub async fn attachment_refs(
        &self,
        scope: &AppUser,
        ids: std::collections::HashSet<String>,
    ) -> std::collections::HashMap<String, crate::domain::models::chat_history::AttachmentRef> {
        use crate::domain::models::chat_history::AttachmentRef;
        use futures_util::{StreamExt, stream};
        let mut refs = stream::iter(ids)
            .map(|id| async move {
                let target = format!("resource:{id}");
                let data = self
                    .graph(scope, Some(&target), Some(1), Some(0))
                    .await
                    .ok()?;
                let node = &data["node"];
                if node["id"] != target || node["node_type"] != "file" {
                    return None;
                }
                let metadata = &node["metadata"];
                let file = AttachmentRef {
                    file_id: id.clone(),
                    name: node["label"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    content_type: metadata["content_type"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    size_bytes: metadata["size_bytes"].as_u64(),
                };
                Some((id, file))
            })
            .buffer_unordered(4);
        let mut found = std::collections::HashMap::new();
        while let Some(result) = refs.next().await {
            if let Some((id, file)) = result {
                found.insert(id, file);
            }
        }
        found
    }

    pub async fn graph(
        &self,
        scope: &AppUser,
        node: Option<&str>,
        limit: Option<usize>,
        depth: Option<usize>,
    ) -> Result<serde_json::Value, GraphError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| GraphError::Unavailable)?
            .pop_if_empty()
            .extend(["api", "v1", "graph"])
            .extend(node.map(|n| ["nodes", n]).into_iter().flatten());
        self.scope_query(&mut url, scope);
        {
            let mut q = url.query_pairs_mut();
            if let Some(limit) = limit {
                q.append_pair("limit", &limit.to_string());
            }
            if let Some(depth) = depth {
                q.append_pair("depth", &depth.to_string());
            }
        }
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| GraphError::Unavailable)?;
        match response.status() {
            s if s.is_success() => {}
            reqwest::StatusCode::NOT_FOUND if node.is_some() => return Err(GraphError::NotFound),
            reqwest::StatusCode::BAD_REQUEST => return Err(GraphError::Invalid),
            _ => return Err(GraphError::Unavailable),
        }
        let mut value: serde_json::Value =
            response.json().await.map_err(|_| GraphError::Unavailable)?;
        let data = value["data"].take();
        let user = (!scope.user_id.is_empty()).then_some(scope.user_id.as_str());
        // Do not trust a malformed or wrong-scope graph, even from a LAN peer.
        let nodes = data["nodes"].as_array().ok_or(GraphError::Unavailable)?;
        let in_scope = nodes.iter().all(|n| {
            n["id"].as_str().is_some_and(|id| !id.is_empty())
                && (n["node_type"] != "memory"
                    || (n["metadata"]["workspace_id"] == self.workspace
                        && n["metadata"]["app_id"] == scope.app_id.as_str()
                        && n["metadata"]["user_uuid_id"].as_str() == user))
        });
        if !in_scope || !data["edges"].is_array() || (node.is_some() && !data["node"].is_object()) {
            return Err(GraphError::Unavailable);
        }
        Ok(data)
    }
    fn scope_query(&self, url: &mut reqwest::Url, scope: &AppUser) {
        url.query_pairs_mut()
            .append_pair("workspace_id", &self.workspace)
            .append_pair("app_id", &scope.app_id)
            .append_pair("user_uuid_id", &scope.user_id);
    }
    /// One call: the file, the scope and the extracted text (8.3).
    pub async fn save_file(
        &self,
        scope: &AppUser,
        file: &DocumentFile,
        text: &str,
    ) -> Result<String, HippoUnavailable> {
        let part = reqwest::multipart::Part::bytes(file.bytes.to_vec())
            .file_name(file.name.clone())
            .mime_str(&file.content_type)
            .or_else(|_| {
                reqwest::multipart::Part::bytes(file.bytes.to_vec())
                    .file_name(file.name.clone())
                    .mime_str("application/octet-stream")
            })
            .map_err(|_| HippoUnavailable)?;
        let form = reqwest::multipart::Form::new()
            .text("workspace_id", self.workspace.clone())
            .text("app_id", scope.app_id.clone())
            .text("user_uuid_id", scope.user_id.clone())
            .text("extracted_text", text.to_owned())
            .part("file", part);
        let url = self
            .base
            .join("api/v1/files")
            .map_err(|_| HippoUnavailable)?;
        let started = std::time::Instant::now();
        let response = self
            .client
            .post(url)
            // Saving a file includes the downstream FSM upload (up to 30s)
            // and its database transaction. Keep ordinary memory reads short.
            .timeout(self.file_timeout)
            .multipart(form)
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(
                    phase = "file_save_transport",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    timeout = error.is_timeout(),
                    connect = error.is_connect(),
                    "Attachment save failed"
                );
                HippoUnavailable
            })?;
        if !response.status().is_success() {
            tracing::warn!(
                phase = "file_save_status",
                status = response.status().as_u16(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Attachment save failed"
            );
            return Err(HippoUnavailable);
        }
        let value: serde_json::Value = response.json().await.map_err(|error| {
            tracing::warn!(
                phase = "file_save_body",
                elapsed_ms = started.elapsed().as_millis() as u64,
                timeout = error.is_timeout(),
                "Attachment save failed"
            );
            HippoUnavailable
        })?;
        let present = |key: &str| value["data"][key].as_str().filter(|id| !id.is_empty());
        let id = present("memory_id")
            .and(present("resource_id"))
            .map(str::to_owned)
            .ok_or_else(|| {
                tracing::warn!(
                    phase = "file_save_contract",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Attachment save failed"
                );
                HippoUnavailable
            })?;
        self.forget_overview(scope).await;
        Ok(id)
    }
    /// The file memory comes from the scoped graph node `resource:{file_id}`.
    /// Its content is the text extracted once at upload (8.5).
    pub async fn file_memory(
        &self,
        scope: &AppUser,
        file_id: &str,
    ) -> Result<FileMemory, GraphError> {
        let node = format!("resource:{file_id}");
        let graph = self.graph(scope, Some(&node), None, Some(0)).await?;
        let nodes = graph["nodes"].as_array().ok_or(GraphError::Unavailable)?;
        let memory = graph["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["target_id"] == node.as_str())
            .filter_map(|e| e["source_id"].as_str())
            .find_map(|id| {
                nodes
                    .iter()
                    .find(|n| n["id"] == id && n["node_type"] == "memory")
            })
            .ok_or(GraphError::Unavailable)?;
        Ok(FileMemory {
            memory_id: memory["id"].as_str().unwrap_or_default().to_owned(),
            name: graph["node"]["label"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            text: memory["metadata"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            content_type: graph["node"]["metadata"]["content_type"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        })
    }
    pub async fn file_content(
        &self,
        scope: &AppUser,
        file_id: &str,
    ) -> Result<FileContent, GraphError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| GraphError::Unavailable)?
            .pop_if_empty()
            .extend(["api", "v1", "resources", file_id, "content"]);
        self.scope_query(&mut url, scope);
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| GraphError::Unavailable)?;
        match response.status() {
            s if s.is_success() => {}
            reqwest::StatusCode::NOT_FOUND => return Err(GraphError::NotFound),
            _ => return Err(GraphError::Unavailable),
        }
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let content_type = header(reqwest::header::CONTENT_TYPE)
            .unwrap_or_else(|| "application/octet-stream".into());
        let disposition = header(reqwest::header::CONTENT_DISPOSITION);
        let bytes = response
            .bytes()
            .await
            .map_err(|_| GraphError::Unavailable)?
            .to_vec();
        Ok(FileContent {
            content_type,
            disposition,
            bytes,
        })
    }
    /// One bulk call with the chat memory ids and the scope (19.4).
    pub async fn delete_memories(
        &self,
        scope: &AppUser,
        ids: &[String],
    ) -> Result<(), HippoUnavailable> {
        let url = self
            .base
            .join("api/v1/memories/delete")
            .map_err(|_| HippoUnavailable)?;
        let user = (!scope.user_id.is_empty()).then_some(scope.user_id.as_str());
        let response = self
            .client
            .post(url)
            .json(&serde_json::json!({
                "workspace_id": self.workspace,
                "app_id": scope.app_id,
                "user_uuid_id": user,
                "memory_ids": ids,
            }))
            .send()
            .await
            .map_err(|_| HippoUnavailable)?;
        if response.status().is_success() {
            self.forget_overview(scope).await;
            Ok(())
        } else {
            Err(HippoUnavailable)
        }
    }
    /// One persona call. The scope always goes in the query; a body adds it
    /// again, because the Hippocampus write routes read it there.
    pub async fn persona_call(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        scope: &AppUser,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), HippoUnavailable> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| HippoUnavailable)?
            .pop_if_empty()
            .extend(["api", "v1"])
            .extend(segments);
        self.scope_query(&mut url, scope);
        url.query_pairs_mut().extend_pairs(query);
        let mut request = self.client.request(method, url);
        if let Some(mut body) = body {
            body["workspace_id"] = self.workspace.clone().into();
            body["app_id"] = scope.app_id.clone().into();
            body["user_uuid_id"] = scope.user_id.clone().into();
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| HippoUnavailable)?;
        let status = response.status().as_u16();
        let value = response.json().await.unwrap_or(serde_json::Value::Null);
        Ok((status, value))
    }
    pub fn workspace(&self) -> &str {
        &self.workspace
    }
    /// Stateless semantic embeddings via Hippocampus (AS3.AI.SEMANTIC.TOPOLOGY.01).
    pub async fn embed(
        &self,
        texts: &[String],
        mode: &str,
    ) -> Result<EmbeddingBatch, HippoUnavailable> {
        if texts.is_empty() {
            return Err(HippoUnavailable);
        }
        let url = self
            .base
            .join("api/v1/embed")
            .map_err(|_| HippoUnavailable)?;
        let response = self
            .client
            .post(url)
            .json(&serde_json::json!({
                "texts": texts,
                "mode": mode,
            }))
            .send()
            .await
            .map_err(|_| HippoUnavailable)?;
        if !response.status().is_success() {
            return Err(HippoUnavailable);
        }
        let parsed: EmbedResponse = response.json().await.map_err(|_| HippoUnavailable)?;
        if parsed.data.embeddings.len() != texts.len() {
            return Err(HippoUnavailable);
        }
        Ok(parsed.data)
    }
}
