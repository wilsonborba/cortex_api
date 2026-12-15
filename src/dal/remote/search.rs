use crate::{
    core::config::{Config, SearchEngine},
    domain::models::{search::*, usage::Pending},
};
use futures_util::StreamExt;
use scraper::{Html, Selector};
use std::sync::Arc;
use url::Url;
pub fn canonical_url(value: &str) -> Option<String> {
    let mut url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    url.set_fragment(None);
    Some(url.into())
}
pub fn duckduckgo_html(
    status: u16,
    body: &str,
    limit: usize,
) -> Result<Vec<SearchHit>, SearchFailure> {
    if status == 202 {
        return Err(SearchFailure::Blocked);
    }
    if status != 200 {
        return Err(SearchFailure::Unavailable);
    }
    let html = Html::parse_document(body);
    let selector = Selector::parse("a.result__a").expect("fixed selector");
    let mut hits = vec![];
    for link in html.select(&selector).take(limit) {
        let Some(href) = link.attr("href") else {
            continue;
        };
        let resolved = Url::parse(href).or_else(|_| {
            Url::parse("https://duckduckgo.com/")
                .expect("fixed URL")
                .join(href)
        });
        let Ok(url) = resolved else { continue };
        let target = url
            .query_pairs()
            .find_map(|(key, value)| {
                if key == "uddg" {
                    Some(value.into_owned())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| url.into());
        if let Some(url) = canonical_url(&target) {
            hits.push(SearchHit {
                title: link.text().collect::<String>().trim().to_owned(),
                url,
            });
        }
    }
    if hits.is_empty()
        && html
            .select(&Selector::parse(".no-results,.result--no-result").expect("fixed selector"))
            .next()
            .is_none()
    {
        return Err(SearchFailure::Blocked);
    }
    Ok(hits)
}
pub fn wikipedia_json(body: &[u8], limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| SearchFailure::InvalidResponse)?;
    let titles = value
        .get(1)
        .and_then(|v| v.as_array())
        .ok_or(SearchFailure::InvalidResponse)?;
    let urls = value
        .get(3)
        .and_then(|v| v.as_array())
        .ok_or(SearchFailure::InvalidResponse)?;
    if titles.len() != urls.len() {
        return Err(SearchFailure::InvalidResponse);
    }
    titles
        .iter()
        .zip(urls)
        .take(limit)
        .map(|(title, url)| {
            Ok(SearchHit {
                title: title.as_str().ok_or(SearchFailure::InvalidResponse)?.into(),
                url: canonical_url(url.as_str().ok_or(SearchFailure::InvalidResponse)?)
                    .ok_or(SearchFailure::InvalidResponse)?,
            })
        })
        .collect()
}
async fn body(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, SearchFailure> {
    let mut stream = response.bytes_stream();
    let mut bytes = vec![];
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| SearchFailure::Unavailable)?;
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(SearchFailure::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub struct DuckDuckGo {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
pub struct Wikipedia {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
impl SearchAdapter for DuckDuckGo {
    fn name(&self) -> &'static str {
        "duckduckgo"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[("q", query)])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            let status = response.status().as_u16();
            if status == 202 {
                return Err(SearchFailure::Blocked);
            }
            if status != 200 {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            let text = std::str::from_utf8(&bytes).map_err(|_| SearchFailure::InvalidResponse)?;
            duckduckgo_html(status, text, self.limit)
        })
    }
}
impl SearchAdapter for Wikipedia {
    fn name(&self) -> &'static str {
        "wikipedia"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let limit = self.limit.to_string();
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[
                    ("action", "opensearch"),
                    ("search", query),
                    ("limit", &limit),
                    ("namespace", "0"),
                    ("format", "json"),
                ])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
        let hits = wikipedia_json(&bytes, self.limit)?;
        if !hits.is_empty() {
            return Ok(hits);
        }
        let response = self
            .client
            .get(&self.endpoint)
            .query(&[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", query),
                ("srlimit", &limit),
                ("format", "json"),
                ("utf8", "1"),
            ])
            .send()
            .await
            .map_err(|_| SearchFailure::Unavailable)?;
        if !response.status().is_success() {
            return Err(SearchFailure::Unavailable);
        }
        let bytes = body(response, self.bytes).await?;
        wikipedia_search_json(&bytes, self.limit)
    })
}
}

pub fn wikipedia_search_json(body: &[u8], limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| SearchFailure::InvalidResponse)?;
    let items = value
        .pointer("/query/search")
        .and_then(|v| v.as_array())
        .ok_or(SearchFailure::InvalidResponse)?;
    let mut hits = Vec::new();
    for item in items.iter().take(limit) {
        let Some(title) = item.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let snippet = item
            .get("snippet")
            .and_then(|v| v.as_str())
            .map(strip_xml_tags)
            .unwrap_or_default();
        let slug = url::form_urlencoded::byte_serialize(title.replace(' ', "_").as_bytes())
            .collect::<String>();
        let raw_url = format!("https://en.wikipedia.org/wiki/{slug}");
        if let Some(url) = canonical_url(&raw_url) {
            let formatted_title = if snippet.is_empty() {
                title.to_owned()
            } else {
                format!("{title}: {snippet}")
            };
            hits.push(SearchHit {
                title: formatted_title,
                url,
            });
        }
    }
    Ok(hits)
}

fn strip_xml_tags(raw: &str) -> String {
    let unescaped = raw
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    let mut out = String::with_capacity(unescaped.len());
    let mut in_tag = false;
    for ch in unescaped.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_tag_inner(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let open_attr = format!("<{tag} ");
    let start = if let Some(pos) = block.find(&open) {
        pos + open.len()
    } else if let Some(pos) = block.find(&open_attr) {
        let gt = block[pos..].find('>')?;
        pos + gt + 1
    } else {
        return None;
    };
    let close = format!("</{tag}>");
    let end_rel = block[start..].find(&close)?;
    let inner = block[start..start + end_rel].trim();
    let stripped = inner
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(inner);
    Some(strip_xml_tags(stripped))
}

fn unwrap_rss_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Ok(parsed) = Url::parse(trimmed)
        && parsed.host_str().is_some_and(|h| h.eq_ignore_ascii_case("www.bing.com") || h.eq_ignore_ascii_case("bing.com"))
        && parsed.path() == "/news/apiclick.aspx"
        && let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "url")
        && let Some(canon) = canonical_url(&target)
    {
        return Some(canon);
    }
    canonical_url(trimmed)
}

pub fn rss_xml(body: &str, limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
    if !body.contains("<rss") && !body.contains("<feed") && !body.contains("<channel") {
        return Err(SearchFailure::InvalidResponse);
    }
    let mut hits = Vec::new();
    let mut rest = body;
    while hits.len() < limit {
        let Some(start) = rest.find("<item") else {
            break;
        };
        let after_start = &rest[start..];
        let Some(end_rel) = after_start.find("</item>") else {
            break;
        };
        let block = &after_start[..end_rel];
        rest = &after_start[end_rel + "</item>".len()..];
        let Some(title) = extract_tag_inner(block, "title").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(raw_link) = extract_tag_inner(block, "link") else {
            continue;
        };
        let Some(url) = unwrap_rss_link(&raw_link) else {
            continue;
        };
        let pub_date = extract_tag_inner(block, "pubDate").unwrap_or_default();
        let description = extract_tag_inner(block, "description").unwrap_or_default();
        let mut full_title = if pub_date.is_empty() {
            title.clone()
        } else {
            format!("{title} ({pub_date})")
        };
        if !description.is_empty() && !description.eq_ignore_ascii_case(&title) {
            let desc_short: String = description.chars().take(180).collect();
            full_title = format!("{full_title} - {desc_short}");
        }
        hits.push(SearchHit {
            title: full_title,
            url,
        });
    }
    Ok(hits)
}

pub fn duckduckgo_instant_json(body: &[u8], limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| SearchFailure::InvalidResponse)?;
    let mut hits = Vec::new();
    if let (Some(raw_url), Some(heading)) = (
        value.get("AbstractURL").and_then(|v| v.as_str()),
        value.get("Heading").and_then(|v| v.as_str()),
    ) && !raw_url.trim().is_empty()
        && let Some(url) = canonical_url(raw_url)
    {
        let abstract_text = value
            .get("AbstractText")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let title = if abstract_text.is_empty() {
            heading.trim().to_owned()
        } else {
            let short: String = abstract_text.chars().take(180).collect();
            format!("{}: {}", heading.trim(), short)
        };
        hits.push(SearchHit { title, url });
    }
    if let Some(topics) = value.get("RelatedTopics").and_then(|v| v.as_array()) {
        for topic in topics {
            if hits.len() >= limit {
                break;
            }
            if let (Some(raw_url), Some(text)) = (
                topic.get("FirstURL").and_then(|v| v.as_str()),
                topic.get("Text").and_then(|v| v.as_str()),
            ) && let Some(url) = canonical_url(raw_url)
                && !text.trim().is_empty()
            {
                let short: String = text.trim().chars().take(180).collect();
                hits.push(SearchHit { title: short, url });
            }
        }
    }
    hits.truncate(limit);
    Ok(hits)
}

pub struct GoogleNewsRss {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
impl SearchAdapter for GoogleNewsRss {
    fn name(&self) -> &'static str {
        "google_news_rss"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[
                    ("q", query),
                    ("hl", "en-US"),
                    ("gl", "US"),
                    ("ceid", "US:en"),
                ])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            let text = std::str::from_utf8(&bytes).map_err(|_| SearchFailure::InvalidResponse)?;
            rss_xml(text, self.limit)
        })
    }
}

pub struct BingNewsRss {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
impl SearchAdapter for BingNewsRss {
    fn name(&self) -> &'static str {
        "bing_news_rss"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[("q", query), ("format", "rss")])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            let text = std::str::from_utf8(&bytes).map_err(|_| SearchFailure::InvalidResponse)?;
            rss_xml(text, self.limit)
        })
    }
}

pub struct WikipediaSearch {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
impl SearchAdapter for WikipediaSearch {
    fn name(&self) -> &'static str {
        "wikipedia_search"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let limit = self.limit.to_string();
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[
                    ("action", "query"),
                    ("list", "search"),
                    ("srsearch", query),
                    ("srlimit", &limit),
                    ("format", "json"),
                    ("utf8", "1"),
                ])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            let hits = wikipedia_search_json(&bytes, self.limit)?;
            if !hits.is_empty() {
                return Ok(hits);
            }
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[
                    ("action", "opensearch"),
                    ("search", query),
                    ("limit", &limit),
                    ("namespace", "0"),
                    ("format", "json"),
                ])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            wikipedia_json(&bytes, self.limit)
        })
    }
}

pub struct DuckDuckGoInstant {
    client: reqwest::Client,
    endpoint: String,
    limit: usize,
    bytes: usize,
}
impl SearchAdapter for DuckDuckGoInstant {
    fn name(&self) -> &'static str {
        "duckduckgo_instant"
    }
    fn search<'a>(&'a self, query: &'a str) -> Pending<'a, Result<Vec<SearchHit>, SearchFailure>> {
        Box::pin(async move {
            let response = self
                .client
                .get(&self.endpoint)
                .query(&[
                    ("q", query),
                    ("format", "json"),
                    ("no_html", "1"),
                    ("skip_disambig", "1"),
                ])
                .send()
                .await
                .map_err(|_| SearchFailure::Unavailable)?;
            if !response.status().is_success() {
                return Err(SearchFailure::Unavailable);
            }
            let bytes = body(response, self.bytes).await?;
            duckduckgo_instant_json(&bytes, self.limit)
        })
    }
}

pub fn adapters(config: &Config) -> Result<Vec<Arc<dyn SearchAdapter>>, SearchFailure> {
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .user_agent(&config.web_user_agent)
        .timeout(config.web_search_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| SearchFailure::Unavailable)?;
    Ok(config
        .search_adapters
        .iter()
        .map(|adapter| match adapter {
            SearchEngine::DuckDuckGo => Arc::new(DuckDuckGo {
                client: client.clone(),
                endpoint: config.duckduckgo_html_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
            SearchEngine::Wikipedia => Arc::new(Wikipedia {
                client: client.clone(),
                endpoint: config.wikipedia_api_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
            SearchEngine::GoogleNewsRss => Arc::new(GoogleNewsRss {
                client: client.clone(),
                endpoint: config.google_news_rss_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
            SearchEngine::BingNewsRss => Arc::new(BingNewsRss {
                client: client.clone(),
                endpoint: config.bing_news_rss_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
            SearchEngine::WikipediaSearch => Arc::new(WikipediaSearch {
                client: client.clone(),
                endpoint: config.wikipedia_api_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
            SearchEngine::DuckDuckGoInstant => Arc::new(DuckDuckGoInstant {
                client: client.clone(),
                endpoint: config.duckduckgo_instant_url.clone(),
                limit: config.search_results_per_adapter,
                bytes: config.web_html_bytes,
            }) as Arc<dyn SearchAdapter>,
        })
        .collect())
}
