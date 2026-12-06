use crate::error::{AppError, Result};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use unicode_casefold::UnicodeCaseFold;
use url::Url;

const PAGE: usize = 5000;
const FOLDERS_PER_QUERY: usize = 50;
pub const MAX_SHELF_FOLDERS: usize = 4 * FOLDERS_PER_QUERY;

pub fn loopback(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)
        .map_err(|_| AppError::coded(400, "invalid_eagle_url", "Invalid loopback URL"))?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(AppError::coded(
            400,
            "invalid_eagle_url",
            "Only an HTTP loopback origin is allowed",
        ));
    }
    Ok(url)
}

pub fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(AppError::invalid("Invalid Eagle ID"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct FolderNode {
    id: String,
    name: String,
    #[serde(default)]
    children: Option<Vec<FolderNode>>,
    #[serde(default, rename = "imageCount")]
    count: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub has_children: bool,
    pub children_count: usize,
    pub total_item_count: Option<u64>,
    #[serde(skip)]
    pub subtree_end: usize,
}

fn flatten(
    nodes: Vec<FolderNode>,
    prefix: &str,
    depth: usize,
    output: &mut Vec<Folder>,
) -> Option<u64> {
    let mut sum = Some(0_u64);
    for node in nodes {
        let path = if depth == 0 {
            node.name.clone()
        } else {
            format!("{prefix}/{}", node.name)
        };
        let children = node.children.unwrap_or_default();
        let index = output.len();
        output.push(Folder {
            id: node.id,
            name: node.name,
            path: String::new(),
            depth,
            has_children: !children.is_empty(),
            children_count: children.len(),
            total_item_count: None,
            subtree_end: 0,
        });
        let child_count = flatten(children, &path, depth + 1, output);
        let count = node
            .count
            .as_u64()
            .or_else(|| node.count.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64));
        let total = count.and_then(|count| count.checked_add(child_count?));
        output[index].path = path;
        output[index].subtree_end = output.len();
        output[index].total_item_count = total;
        sum = sum.and_then(|sum| sum.checked_add(total?));
    }
    sum
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub ext: String,
    #[serde(default)]
    pub folders: Vec<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub fn item_path(library: &Path, item: &Item, thumb: bool) -> Result<PathBuf> {
    item_path_in_library(&dunce::canonicalize(library)?, item, thumb)
}

pub(crate) fn item_path_in_library(library: &Path, item: &Item, thumb: bool) -> Result<PathBuf> {
    validate_id(&item.id)?;
    let ext = item.ext.trim_start_matches('.');
    if item.name.contains(['/', '\\', ':', '\0'])
        || !matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpeg" | "jpg" | "webp"
        )
    {
        return Err(AppError::new(403, "Invalid Eagle file path"));
    }
    let directory = library.join("images").join(format!("{}.info", item.id));
    if dunce::canonicalize(&directory)? != directory {
        return Err(AppError::new(403, "Eagle directory escaped the library"));
    }
    let primary = directory.join(format!("{}.{ext}", item.name));
    let target = if !item.name.to_ascii_lowercase().starts_with(".eir-") && primary.is_file() {
        primary
    } else {
        let mut candidates = vec![];
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                && path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                    !s.starts_with('.') && !s.to_ascii_lowercase().ends_with("_thumbnail")
                })
            {
                candidates.push(path);
            }
        }
        if candidates.len() == 1 {
            candidates.remove(0)
        } else {
            let folded: String = item.name.case_fold().collect();
            let mut matching = candidates.into_iter().filter(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.case_fold().eq(folded.chars()))
            });
            match (matching.next(), matching.next()) {
                (Some(path), None) => path,
                _ => return Err(AppError::new(404, "Eagle image not found")),
            }
        }
    };
    let target = checked_file(&directory, &target)?;
    if thumb {
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(AppError::internal)?;
        for name in [&item.name, stem] {
            for ext in ["png", "jpg", "jpeg", "webp"] {
                let thumbnail = directory.join(format!("{name}_thumbnail.{ext}"));
                if thumbnail.is_file() {
                    return checked_file(&directory, &thumbnail);
                }
            }
        }
    }
    Ok(target)
}

fn checked_file(directory: &Path, path: &Path) -> Result<PathBuf> {
    let resolved = dunce::canonicalize(path)?;
    if resolved.parent() != Some(directory) || fs::symlink_metadata(path)?.file_type().is_symlink()
    {
        return Err(AppError::new(403, "Eagle file escaped its item directory"));
    }
    if !resolved.is_file() {
        return Err(AppError::new(404, "Eagle image not found"));
    }
    Ok(resolved)
}

pub struct Eagle {
    origin: Url,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct Response<T> {
    status: Option<String>,
    data: Option<T>,
}

impl Eagle {
    pub fn new(origin: &str) -> Result<Self> {
        let origin = loopback(origin)?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| AppError::eagle())?;
        Ok(Self { origin, http })
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(self.origin.join(path).expect("constant API path"))
    }

    async fn data_as<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<Option<T>> {
        let response = request
            .send()
            .await
            .map_err(|_| AppError::coded(502, "eagle_connection", "Could not connect to Eagle"))?;
        if !response.status().is_success() {
            return Err(AppError::eagle());
        }
        let received: Response<T> = response.json().await.map_err(|_| AppError::eagle())?;
        if received.status.is_some_and(|status| status != "success") {
            return Err(AppError::eagle());
        }
        Ok(received.data)
    }

    pub async fn library(&self) -> Result<PathBuf> {
        let data: Value = Self::data_as(self.get("/api/library/info"))
            .await?
            .ok_or_else(AppError::eagle)?;
        let data = data.get("library").unwrap_or(&data);
        let path = data["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(AppError::eagle)?;
        dunce::canonicalize(path).map_err(|_| AppError::eagle())
    }

    pub async fn refresh_thumbnail(&self, id: &str) -> Result<()> {
        validate_id(id)?;
        let url = self
            .origin
            .join("/api/item/refreshThumbnail")
            .expect("constant API path");
        Self::data_as::<IgnoredAny>(self.http.post(url).json(&json!({"id": id}))).await?;
        Ok(())
    }

    async fn page(&self, folders: Option<&str>, offset: usize) -> Result<Vec<Item>> {
        let mut request = self.get("/api/item/list").query(&[("limit", PAGE)]);
        if offset > 0 {
            request = request.query(&[("offset", offset)]);
        }
        if let Some(folders) = folders {
            request = request.query(&[("folders", folders)]);
        }
        Self::data_as(request).await?.ok_or_else(AppError::eagle)
    }

    pub async fn items(&self, ids: &[String]) -> Result<Vec<Item>> {
        let mut unique = HashSet::new();
        let ids: Vec<_> = ids
            .iter()
            .filter(|id| validate_id(id).is_ok())
            .filter(|id| unique.insert(*id))
            .cloned()
            .collect();
        let mut items = HashMap::new();
        for chunk in ids.chunks(FOLDERS_PER_QUERY) {
            let filter = chunk.join(",");
            let mut page_ids = HashSet::new();
            for offset in 0.. {
                let page = self.page(Some(&filter), offset).await?;
                let complete = page.len() < PAGE;
                let previous = page_ids.len();
                for item in page {
                    page_ids.insert(item.id.clone());
                    if !item.id.is_empty() && item.folders.iter().any(|id| chunk.contains(id)) {
                        items.entry(item.id.clone()).or_insert(item);
                    }
                }
                if complete {
                    break;
                }
                if page_ids.len() == previous {
                    return Err(AppError::eagle());
                }
            }
        }
        let mut items: Vec<_> = items.into_values().collect();
        items.sort_by_cached_key(|item| {
            (
                item.name.as_str().case_fold().collect::<String>(),
                item.id.clone(),
            )
        });
        Ok(items)
    }

    pub async fn folder_tree(&self) -> Result<Vec<Folder>> {
        let nodes = Self::data_as(self.get("/api/folder/list"))
            .await?
            .ok_or_else(AppError::eagle)?;
        let mut folders = vec![];
        flatten(nodes, "", 0, &mut folders);
        Ok(folders)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_builds_exclusive_subtree_ranges_and_checked_totals() {
        let nodes = serde_json::from_value(json!([
            {"id":"root","name":"Root","imageCount":2,"children":[
                {"id":"branch","name":"Branch","imageCount":3,"children":[
                    {"id":"leaf","name":"Leaf","imageCount":5}
                ]},
                {"id":"sibling","name":"Sibling","imageCount":7}
            ]},
            {"id":"unknown","name":"Unknown","imageCount":1,"children":[
                {"id":"missing","name":"Missing","children":null}
            ]},
            {"id":"overflow","name":"Overflow","imageCount":u64::MAX,"children":[
                {"id":"one","name":"One","imageCount":1}
            ]}
        ]))
        .unwrap();
        let mut folders = vec![];
        assert_eq!(flatten(nodes, "", 0, &mut folders), None);
        let ranges: Vec<_> = folders.iter().map(|folder| folder.subtree_end).collect();
        assert_eq!(ranges, [4, 3, 3, 4, 6, 6, 8, 8]);
        let totals: Vec<_> = folders
            .iter()
            .map(|folder| folder.total_item_count)
            .collect();
        assert_eq!(
            totals,
            [
                Some(17),
                Some(8),
                Some(5),
                Some(7),
                None,
                None,
                None,
                Some(1)
            ]
        );
        assert_eq!(folders[2].path, "Root/Branch/Leaf");
    }
}
