//! 外部创作仓库发布同步模块 (`rustpress publish`)
//!
//! 打通“独立仓库（专题合集图文/图录、整本拆书、外部链接） -> 博客 source/ -> RustPress 静态构建发布”闭环：
//! - 图文（`图文/` 或普通长文） -> 博客文章 (`source/YYYY/N.md`) 或专栏 (`source/columns/<slug>/`)
//! - 图录（`图录/` 或 `article_type: newspic` 贴图） -> 博客状态 (`source/tweets/YYYY/MM/<id>.md`, 含 `images: [...]`)
//! - 拆完的书（独立拆书仓库） -> 整本专栏 (`source/columns/<slug>/README.md` + 章节 + `catalog`)
//! - 幂等更新：通过 `publish_source` 指纹识别已发布条目，重复运行只原地更新不重复建文。

use crate::error::{Error, Result};
use chrono::Local;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PublishManifest {
    #[serde(default)]
    pub items: Vec<PublishItem>,
    #[serde(default)]
    pub collections: Vec<PublishCollection>,
    #[serde(default)]
    pub books: Vec<PublishBook>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishItem {
    #[serde(alias = "url")]
    pub path: String,
    #[serde(default = "default_auto")]
    pub r#type: String,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishCollection {
    pub slug: String,
    pub source: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_collection_mode")]
    pub mode: String, // "both" | "column" | "article" | "tweet"
    #[serde(default = "default_true")]
    pub include_tulu: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishBook {
    pub slug: String,
    pub source: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
}

fn default_auto() -> String {
    "auto".to_string()
}

fn default_collection_mode() -> String {
    "both".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default)]
pub struct PublishOptions {
    pub urls: Vec<String>,
    pub kind: String,
    pub slug: Option<String>,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub add_to_manifest: bool,
    pub dry_run: bool,
    pub manifest_path: Option<String>,
}

struct ParsedDoc {
    fm: serde_yaml::Mapping,
    body: String,
}

const STARTER_MANIFEST: &str = r#"# RustPress 外部仓库发布清单 (source/publish.toml)
# 在下方添加你要同步到博客的合集、单篇图文/图录链接或整本拆书目录，
# 然后运行 `rustpress publish` 即可增量同步进 source/ 并自动更新，不重复生成。

# 示例 1：加入整套专题合集（图文 -> 博客专栏，图录 -> 博客状态动态）
# [[collections]]
# slug = "ai-tools"
# title = "AI工具与方法"
# description = "用大白话手把手教普通人用好 AI 工具，干活写字更省心。"
# source = "/Users/jsmn/workspace/AI工具与方法"
# mode = "both"
# include_tulu = true
# tags = ["AI工具与方法"]

# 示例 2：加入单个图文或图录链接（支持本地路径或 GitHub blob URL）
# [[items]]
# path = "/Users/jsmn/workspace/AI工具与方法/图录/06-谷歌开源了一个能让AI自己优化自己的框架.md"
# type = "auto"
# tags = ["AI工具与方法"]

# 示例 3：加入整本拆完的书（自动忽略 笔记/ 与 设计/，整本渲染进专栏）
# [[books]]
# slug = "viral-contagious"
# title = "《疯传》拆书专栏"
# source = "/Users/jsmn/workspace/某本拆完的书"
# tags = ["拆书"]
"#;

pub fn run_publish(md_dir: &str, opts: &PublishOptions) -> Result<()> {
    let source_dir = crate::commands::check_source_dir(md_dir)?;
    let manifest_file = match &opts.manifest_path {
        Some(p) => PathBuf::from(p),
        None => source_dir.join("publish.toml"),
    };

    if !opts.urls.is_empty() {
        for raw_url in &opts.urls {
            publish_one_url(&source_dir, raw_url, opts, &manifest_file)?;
        }
        return Ok(());
    }

    if !manifest_file.exists() {
        if !opts.dry_run {
            fs::write(&manifest_file, STARTER_MANIFEST)?;
            println!("📝 已初始化发布清单模板: {}", manifest_file.display());
            println!("   请编辑该文件添加合集/文章链接/拆书，或直接使用 `rustpress publish --url <路径或链接> --add`。");
        } else {
            println!("[dry-run] 将初始化发布清单模板: {}", manifest_file.display());
        }
        return Ok(());
    }

    let raw = fs::read_to_string(&manifest_file)?;
    let manifest: PublishManifest = toml::from_str(&raw)
        .map_err(|e| Error::Config(format!("解析 {} 失败: {}", manifest_file.display(), e)))?;

    println!(
        "🚀 开始同步发布清单: {} 个合集, {} 本拆书, {} 个单篇条目",
        manifest.collections.len(),
        manifest.books.len(),
        manifest.items.len()
    );

    let mut existing_index = scan_published_sources(&source_dir);

    for col in &manifest.collections {
        sync_collection(&source_dir, col, opts.dry_run, &mut existing_index)?;
    }
    for book in &manifest.books {
        sync_book(&source_dir, book, opts.dry_run, &mut existing_index)?;
    }
    for item in &manifest.items {
        sync_item(&source_dir, item, opts.dry_run, &mut existing_index)?;
    }

    println!("✨ 发布同步完成！");
    Ok(())
}

fn publish_one_url(
    source_dir: &Path,
    raw_url: &str,
    opts: &PublishOptions,
    manifest_file: &Path,
) -> Result<()> {
    let mut existing_index = scan_published_sources(source_dir);
    let kind = opts.kind.trim().to_lowercase();
    let local_cand = resolve_local_path(raw_url);

    let detected_kind = if kind != "auto" && !kind.is_empty() {
        kind
    } else if let Some(ref p) = local_cand {
        if p.is_dir() {
            if p.join("图文").is_dir() || p.join("图录").is_dir() {
                "collection".to_string()
            } else {
                "book".to_string()
            }
        } else {
            "auto".to_string()
        }
    } else {
        "auto".to_string()
    };

    match detected_kind.as_str() {
        "collection" => {
            let src_str = local_cand
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| raw_url.to_string());
            let dir_name = Path::new(&src_str)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("collection")
                .to_string();
            let slug = opts
                .slug
                .clone()
                .unwrap_or_else(|| default_slug_for_name(&dir_name));
            let col = PublishCollection {
                slug,
                source: src_str,
                title: opts.title.clone().or(Some(dir_name)),
                description: None,
                mode: "both".to_string(),
                include_tulu: true,
                tags: opts.tags.clone(),
                draft: false,
            };
            sync_collection(source_dir, &col, opts.dry_run, &mut existing_index)?;
            if opts.add_to_manifest && !opts.dry_run {
                append_collection_to_manifest(manifest_file, &col)?;
            }
        }
        "book" => {
            let src_str = local_cand
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| raw_url.to_string());
            let dir_name = Path::new(&src_str)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("book")
                .to_string();
            let slug = opts
                .slug
                .clone()
                .unwrap_or_else(|| default_slug_for_name(&dir_name));
            let book = PublishBook {
                slug,
                source: src_str,
                title: opts.title.clone().or(Some(dir_name)),
                description: None,
                tags: if opts.tags.is_empty() {
                    vec!["拆书".to_string()]
                } else {
                    opts.tags.clone()
                },
                draft: false,
            };
            sync_book(source_dir, &book, opts.dry_run, &mut existing_index)?;
            if opts.add_to_manifest && !opts.dry_run {
                append_book_to_manifest(manifest_file, &book)?;
            }
        }
        _ => {
            let item = PublishItem {
                path: raw_url.to_string(),
                r#type: detected_kind,
                column: opts.slug.clone(),
                title: opts.title.clone(),
                tags: opts.tags.clone(),
                draft: false,
            };
            sync_item(source_dir, &item, opts.dry_run, &mut existing_index)?;
            if opts.add_to_manifest && !opts.dry_run {
                append_item_to_manifest(manifest_file, &item)?;
            }
        }
    }
    Ok(())
}

fn default_slug_for_name(name: &str) -> String {
    match name {
        "AI工具与方法" => "ai-tools".to_string(),
        "健康养生" => "health".to_string(),
        "公众号写作" => "wechat-writing".to_string(),
        "幽默搞笑" => "humor".to_string(),
        "生活情感" => "life".to_string(),
        "艺术论" => "art-theory".to_string(),
        _ => {
            let ascii: String = name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                .collect();
            let trimmed = ascii.trim_matches('-').to_string();
            if trimmed.is_empty() {
                format!("book-{}", Local::now().format("%Y%m%d%H%M%S"))
            } else {
                trimmed
            }
        }
    }
}

fn split_frontmatter(raw: &str) -> ParsedDoc {
    let fm_re = Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---\r?\n?(.*)$").unwrap();
    if let Some(caps) = fm_re.captures(raw) {
        let yaml_str = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let body = caps.get(2).map(|m| m.as_str()).unwrap_or("").to_string();
        let fm = serde_yaml::from_str::<serde_yaml::Mapping>(yaml_str).unwrap_or_default();
        ParsedDoc { fm, body }
    } else {
        ParsedDoc {
            fm: serde_yaml::Mapping::new(),
            body: raw.to_string(),
        }
    }
}

fn fm_str(fm: &serde_yaml::Mapping, key: &str) -> Option<String> {
    fm.get(&serde_yaml::Value::String(key.to_string()))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn fm_string_list(fm: &serde_yaml::Mapping, key: &str) -> Vec<String> {
    let Some(val) = fm.get(&serde_yaml::Value::String(key.to_string())) else {
        return Vec::new();
    };
    match val {
        serde_yaml::Value::Sequence(seq) => seq
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        serde_yaml::Value::String(s) => s
            .split(|c| c == '、' || c == ',' || c == '，')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_h1_title(body: &str) -> Option<String> {
    for line in body.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("# ") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn normalize_datetime(raw: Option<String>) -> String {
    if let Some(s) = raw {
        let clean = s.replace('/', "-").replace('T', " ");
        let trimmed = clean.trim().trim_matches('"').trim_matches('\'');
        if trimmed.len() >= 19 {
            return trimmed[..19].to_string();
        }
        if trimmed.len() == 16 {
            return format!("{}:00", trimmed);
        }
        if trimmed.len() == 10 {
            return format!("{} 12:00:00", trimmed);
        }
    }
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn scan_published_sources(source_dir: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    for entry in walkdir::WalkDir::new(source_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md") {
            if let Ok(txt) = fs::read_to_string(p) {
                let parsed = split_frontmatter(&txt);
                if let Some(src) = fm_str(&parsed.fm, "publish_source") {
                    map.insert(src, p.to_path_buf());
                }
            }
        }
    }
    map
}

fn resolve_local_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if let Some(gh) = parse_github_url(trimmed) {
        // 优先匹配 170 本地同源仓库（快且免外网请求）
        let workspace = Path::new("/Users/jsmn/workspace");
        let mapped_name = match gh.repo.as_str() {
            "ai-tools-and-methods" => Some("AI工具与方法"),
            "health-and-wellness" => Some("健康养生"),
            "wechat-writing" => Some("公众号写作"),
            "humor-and-comedy" => Some("幽默搞笑"),
            "life-and-emotion" => Some("生活情感"),
            "art-theory-notes" => Some("艺术论"),
            other => Some(other),
        };
        if let Some(name) = mapped_name {
            let cand = if gh.subpath.is_empty() {
                workspace.join(name)
            } else {
                workspace.join(name).join(&gh.subpath)
            };
            if cand.exists() {
                return Some(cand);
            }
        }
        return None;
    }

    let p = Path::new(trimmed);
    if p.exists() {
        return Some(p.to_path_buf());
    }
    None
}

struct GitHubUrlParts {
    owner: String,
    repo: String,
    branch: String,
    subpath: String,
}

fn parse_github_url(url: &str) -> Option<GitHubUrlParts> {
    let blob_re = Regex::new(r"^https?://github\.com/([^/]+)/([^/]+)/(?:blob|tree)/([^/]+)/(.+)$").unwrap();
    if let Some(c) = blob_re.captures(url) {
        return Some(GitHubUrlParts {
            owner: c[1].to_string(),
            repo: c[2].trim_end_matches(".git").to_string(),
            branch: c[3].to_string(),
            subpath: c[4].to_string(),
        });
    }
    let repo_re = Regex::new(r"^https?://github\.com/([^/]+)/([^/]+?)(?:\.git)?/?$").unwrap();
    if let Some(c) = repo_re.captures(url) {
        return Some(GitHubUrlParts {
            owner: c[1].to_string(),
            repo: c[2].to_string(),
            branch: "main".to_string(),
            subpath: String::new(),
        });
    }
    let raw_re = Regex::new(r"^https?://raw\.githubusercontent\.com/([^/]+)/([^/]+)/([^/]+)/(.+)$").unwrap();
    if let Some(c) = raw_re.captures(url) {
        return Some(GitHubUrlParts {
            owner: c[1].to_string(),
            repo: c[2].to_string(),
            branch: c[3].to_string(),
            subpath: c[4].to_string(),
        });
    }
    None
}

enum SourceContent {
    Local { file_path: PathBuf, content: String },
    Remote { gh: GitHubUrlParts, content: String },
}

fn fetch_source_markdown(raw_path_or_url: &str) -> Result<SourceContent> {
    if let Some(local_p) = resolve_local_path(raw_path_or_url) {
        if !local_p.is_file() {
            return Err(Error::Other(format!("源路径不是 Markdown 文件: {}", local_p.display())));
        }
        let content = fs::read_to_string(&local_p)?;
        return Ok(SourceContent::Local {
            file_path: local_p,
            content,
        });
    }

    if let Some(gh) = parse_github_url(raw_path_or_url) {
        let api_endpoint = format!(
            "repos/{}/{}/contents/{}?ref={}",
            gh.owner, gh.repo, gh.subpath, gh.branch
        );
        let out = Command::new("gh")
            .args(["api", &api_endpoint, "-H", "Accept: application/vnd.github.raw"])
            .output()
            .map_err(Error::Io)?;
        if !out.status.success() {
            return Err(Error::Other(format!(
                "无法通过 gh api 拉取 GitHub 文件 {}: {}",
                raw_path_or_url,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let content = String::from_utf8_lossy(&out.stdout).to_string();
        return Ok(SourceContent::Remote { gh, content });
    }

    Err(Error::Other(format!("未找到本地文件且无法解析远程链接: {}", raw_path_or_url)))
}

fn fetch_image_to_target(
    src: &SourceContent,
    rel_img: &str,
    dest_assets_dir: &Path,
    prefix: &str,
) -> Option<String> {
    let clean_rel = rel_img.trim().trim_start_matches("./");
    if clean_rel.starts_with("http://") || clean_rel.starts_with("https://") || clean_rel.starts_with('/') {
        return Some(rel_img.to_string());
    }
    let orig_name = Path::new(clean_rel).file_name()?.to_str()?;
    let target_name = if prefix.is_empty() {
        orig_name.to_string()
    } else {
        format!("{}_{}", prefix, orig_name)
    };
    let dest_file = dest_assets_dir.join(&target_name);
    let _ = fs::create_dir_all(dest_assets_dir);

    match src {
        SourceContent::Local { file_path, .. } => {
            let base_dir = file_path.parent()?;
            let src_img = base_dir.join(clean_rel);
            if src_img.is_file() {
                if fs::copy(&src_img, &dest_file).is_ok() {
                    return Some(format!("assets/{}", target_name));
                }
            }
        }
        SourceContent::Remote { gh, .. } => {
            let parent_sub = Path::new(&gh.subpath).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            let remote_rel = if parent_sub.is_empty() {
                clean_rel.to_string()
            } else {
                format!("{}/{}", parent_sub.trim_end_matches('/'), clean_rel)
            };
            let api_endpoint = format!(
                "repos/{}/{}/contents/{}?ref={}",
                gh.owner, gh.repo, remote_rel, gh.branch
            );
            if let Ok(out) = Command::new("gh")
                .args(["api", &api_endpoint, "-H", "Accept: application/vnd.github.raw"])
                .output()
            {
                if out.status.success() && fs::write(&dest_file, &out.stdout).is_ok() {
                    return Some(format!("assets/{}", target_name));
                }
            }
        }
    }
    None
}

fn determine_item_kind(src: &SourceContent, parsed: &ParsedDoc, item: &PublishItem) -> String {
    let explicit = item.r#type.trim().to_lowercase();
    if explicit != "auto" && !explicit.is_empty() {
        return explicit;
    }
    if item.column.is_some() {
        return "column".to_string();
    }
    if fm_str(&parsed.fm, "article_type").as_deref() == Some("newspic") {
        return "tweet".to_string();
    }
    let path_str = match src {
        SourceContent::Local { file_path, .. } => file_path.to_string_lossy().to_string(),
        SourceContent::Remote { gh, .. } => gh.subpath.clone(),
    };
    if path_str.contains("图录") || path_str.contains("newspic") {
        return "tweet".to_string();
    }
    "article".to_string()
}

fn next_numbered_md(dir: &Path) -> u64 {
    let mut max_num = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("md") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(n) = stem.parse::<u64>() {
                        if n > max_num {
                            max_num = n;
                        }
                    }
                }
            }
        }
    }
    max_num + 1
}

fn sync_item(
    source_dir: &Path,
    item: &PublishItem,
    dry_run: bool,
    existing_index: &mut HashMap<String, PathBuf>,
) -> Result<()> {
    let src = fetch_source_markdown(&item.path)?;
    let raw_md = match &src {
        SourceContent::Local { content, .. } | SourceContent::Remote { content, .. } => content,
    };
    let parsed = split_frontmatter(raw_md);
    let kind = determine_item_kind(&src, &parsed, item);

    let source_key = match &src {
        SourceContent::Local { file_path, .. } => file_path.to_string_lossy().to_string(),
        SourceContent::Remote { .. } => item.path.clone(),
    };

    let raw_title = item
        .title
        .clone()
        .or_else(|| fm_str(&parsed.fm, "title"))
        .or_else(|| extract_h1_title(&parsed.body))
        .unwrap_or_else(|| {
            Path::new(&source_key)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("未命名")
                .to_string()
        });

    let dt = normalize_datetime(fm_str(&parsed.fm, "createTime").or_else(|| fm_str(&parsed.fm, "date")));
    let year = &dt[0..4];
    let month = &dt[5..7];

    let mut tags = item.tags.clone();
    if tags.is_empty() {
        tags = fm_string_list(&parsed.fm, "tags");
    }

    let img_re = Regex::new(r#"!\[([^\]]*)\]\(([^)\s]+)(?:\s+"([^"]*)")?\)"#).unwrap();

    if kind == "tweet" {
        let target_file = if let Some(prev) = existing_index.get(&source_key) {
            prev.clone()
        } else {
            let tweets_dir = source_dir.join("tweets").join(year).join(month);
            if !dry_run {
                fs::create_dir_all(&tweets_dir)?;
            }
            let base_id: u64 = dt
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or_else(|_| {
                    Local::now().format("%Y%m%d%H%M%S").to_string().parse().unwrap_or(20261220120000)
                });
            let mut candidate_id = base_id;
            while tweets_dir.join(format!("{}.md", candidate_id)).exists() {
                candidate_id += 1;
            }
            tweets_dir.join(format!("{}.md", candidate_id))
        };

        let slug_prefix = target_file.file_stem().and_then(|s| s.to_str()).unwrap_or("tweet");
        let dest_assets = target_file.parent().unwrap().join("assets");

        let mut images: Vec<String> = Vec::new();
        let mut clean_lines: Vec<String> = Vec::new();
        let mut skipped_h1 = false;
        for line in parsed.body.lines() {
            let t = line.trim();
            if !skipped_h1 && t.starts_with("# ") {
                skipped_h1 = true;
                continue;
            }
            if img_re.is_match(t) {
                for cap in img_re.captures_iter(t) {
                    let img_path = &cap[2];
                    if !dry_run {
                        if let Some(copied) = fetch_image_to_target(&src, img_path, &dest_assets, slug_prefix) {
                            images.push(copied);
                        }
                    } else {
                        images.push(format!("assets/{}_{}", slug_prefix, img_path.trim_start_matches("assets/")));
                    }
                }
                let stripped = img_re.replace_all(line, "").trim().to_string();
                if !stripped.is_empty() {
                    clean_lines.push(stripped);
                }
            } else {
                clean_lines.push(line.to_string());
            }
        }
        // 也兼容 frontmatter 自带的 images
        for extra_img in fm_string_list(&parsed.fm, "images") {
            if !dry_run {
                if let Some(copied) = fetch_image_to_target(&src, &extra_img, &dest_assets, slug_prefix) {
                    if !images.contains(&copied) {
                        images.push(copied);
                    }
                }
            }
        }

        let clean_body = clean_lines.join("\n").trim().to_string();
        let tweet_text = if clean_body.is_empty() {
            format!("【{}】", raw_title)
        } else {
            format!("【{}】\n\n{}", raw_title, clean_body)
        };

        let mut fm = String::new();
        fm.push_str("---\n");
        fm.push_str(&format!("date: {}\n", dt));
        fm.push_str("layout: tweet\n");
        if item.draft {
            fm.push_str("draft: true\n");
        }
        if !images.is_empty() {
            fm.push_str("images:\n");
            for im in &images {
                fm.push_str(&format!("  - \"{}\"\n", im));
            }
        }
        if !tags.is_empty() {
            fm.push_str("tags:\n");
            for t in &tags {
                fm.push_str(&format!("  - \"{}\"\n", t));
            }
        }
        fm.push_str(&format!("publish_source: \"{}\"\n", source_key.replace('"', "\\\"")));
        fm.push_str("---\n\n");
        fm.push_str(&tweet_text);
        fm.push('\n');

        if dry_run {
            println!("[dry-run][状态/tweet] {} -> {}", raw_title, target_file.display());
        } else {
            fs::write(&target_file, fm)?;
            existing_index.insert(source_key, target_file.clone());
            println!("✅ [状态/图录] {} -> {}", raw_title, target_file.display());
        }
        return Ok(());
    }

    if kind == "column" {
        let col_slug = item.column.as_deref().unwrap_or("imported");
        let col_dir = source_dir.join("columns").join(col_slug);
        let dest_assets = col_dir.join("assets");
        if !dry_run {
            fs::create_dir_all(&dest_assets)?;
        }
        let file_name = Path::new(&source_key)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("chapter.md")
            .to_string();
        let target_file = existing_index
            .get(&source_key)
            .cloned()
            .unwrap_or_else(|| col_dir.join(&file_name));

        let rewritten_body = rewrite_body_images(&src, &parsed.body, &dest_assets, "", dry_run);
        let mut out = String::new();
        out.push_str("---\n");
        out.push_str(&format!("title: \"{}\"\n", raw_title.replace('"', "\\\"")));
        out.push_str(&format!("date: {}\n", dt));
        out.push_str("layout: doc-item\n");
        if item.draft {
            out.push_str("draft: true\n");
        }
        if !tags.is_empty() {
            out.push_str("tags:\n");
            for t in &tags {
                out.push_str(&format!("  - \"{}\"\n", t));
            }
        }
        out.push_str(&format!("publish_source: \"{}\"\n", source_key.replace('"', "\\\"")));
        out.push_str("---\n\n");
        out.push_str(rewritten_body.trim_start());
        if !out.ends_with('\n') {
            out.push('\n');
        }

        if dry_run {
            println!("[dry-run][专栏文章] {} -> {}", raw_title, target_file.display());
        } else {
            fs::write(&target_file, out)?;
            existing_index.insert(source_key, target_file.clone());
            println!("✅ [专栏文章] {} -> {}", raw_title, target_file.display());
            let _ = crate::commands::make_catalog(&source_dir.to_string_lossy(), Some(col_slug), false);
        }
        return Ok(());
    }

    // 默认: article -> source/YYYY/N.md
    let year_dir = source_dir.join(year);
    if !dry_run {
        fs::create_dir_all(&year_dir)?;
    }
    let target_file = if let Some(prev) = existing_index.get(&source_key) {
        prev.clone()
    } else {
        let next_n = next_numbered_md(&year_dir);
        year_dir.join(format!("{}.md", next_n))
    };
    let prefix = target_file.file_stem().and_then(|s| s.to_str()).unwrap_or("post");
    let dest_assets = target_file.parent().unwrap().join("assets");
    let rewritten_body = rewrite_body_images(&src, &parsed.body, &dest_assets, prefix, dry_run);

    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("title: \"{}\"\n", raw_title.replace('"', "\\\"")));
    out.push_str(&format!("createTime: {}\n", dt));
    out.push_str("layout: blog\n");
    if item.draft {
        out.push_str("draft: true\n");
    }
    if !tags.is_empty() {
        out.push_str("tags:\n");
        for t in &tags {
            out.push_str(&format!("  - \"{}\"\n", t));
        }
    }
    out.push_str(&format!("publish_source: \"{}\"\n", source_key.replace('"', "\\\"")));
    out.push_str("---\n\n");
    out.push_str(rewritten_body.trim_start());
    if !out.ends_with('\n') {
        out.push('\n');
    }

    if dry_run {
        println!("[dry-run][博客文章] {} -> {}", raw_title, target_file.display());
    } else {
        fs::write(&target_file, out)?;
        existing_index.insert(source_key, target_file.clone());
        println!("✅ [博客文章] {} -> {}", raw_title, target_file.display());
    }
    Ok(())
}

fn rewrite_body_images(
    src: &SourceContent,
    body: &str,
    dest_assets: &Path,
    prefix: &str,
    dry_run: bool,
) -> String {
    let img_re = Regex::new(r#"!\[([^\]]*)\]\(([^)\s]+)(?:\s+"([^"]*)")?\)"#).unwrap();
    img_re
        .replace_all(body, |caps: &regex::Captures| {
            let alt = &caps[1];
            let orig_path = &caps[2];
            let title_part = caps.get(3).map(|m| format!(" \"{}\"", m.as_str())).unwrap_or_default();
            if dry_run {
                caps[0].to_string()
            } else if let Some(new_path) = fetch_image_to_target(src, orig_path, dest_assets, prefix) {
                format!("![{}]({}{})", alt, new_path, title_part)
            } else {
                caps[0].to_string()
            }
        })
        .to_string()
}

fn sync_collection(
    source_dir: &Path,
    col: &PublishCollection,
    dry_run: bool,
    existing_index: &mut HashMap<String, PathBuf>,
) -> Result<()> {
    let src_root = resolve_local_path(&col.source)
        .ok_or_else(|| Error::Other(format!("合集目录不存在: {}", col.source)))?;

    let news_dir = if src_root.join("图文").is_dir() {
        Some(src_root.join("图文"))
    } else if !src_root.join("图录").is_dir() {
        Some(src_root.clone())
    } else {
        None
    };

    let tulu_dir = if src_root.join("图录").is_dir() {
        Some(src_root.join("图录"))
    } else {
        None
    };

    let mode = col.mode.trim().to_lowercase();
    if matches!(mode.as_str(), "both" | "column") {
        if let Some(ref nd) = news_dir {
            let book_view = PublishBook {
                slug: col.slug.clone(),
                source: nd.to_string_lossy().to_string(),
                title: col.title.clone(),
                description: col.description.clone(),
                tags: col.tags.clone(),
                draft: col.draft,
            };
            sync_book(source_dir, &book_view, dry_run, existing_index)?;
        }
    } else if mode == "article" {
        if let Some(ref nd) = news_dir {
            sync_dir_items(source_dir, nd, "article", &col.tags, col.draft, dry_run, existing_index)?;
        }
    }

    if col.include_tulu || mode == "tweet" || mode == "both" {
        if let Some(ref td) = tulu_dir {
            let mut tweet_tags = col.tags.clone();
            if let Some(ref t) = col.title {
                let tag_name = format!("{}图录", t);
                if !tweet_tags.contains(&tag_name) {
                    tweet_tags.push(tag_name);
                }
            }
            sync_dir_items(source_dir, td, "tweet", &tweet_tags, col.draft, dry_run, existing_index)?;
        }
    }
    Ok(())
}

fn sync_dir_items(
    source_dir: &Path,
    dir: &Path,
    item_type: &str,
    tags: &[String],
    draft: bool,
    dry_run: bool,
    existing_index: &mut HashMap<String, PathBuf>,
) -> Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|s| s.to_str()) == Some("md")
                && !matches!(
                    p.file_name().and_then(|s| s.to_str()),
                    Some("00-Meta.md" | "Meta.md" | "README.md")
                )
        })
        .collect();
    files.sort_by(|a, b| {
        let na = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let nb = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        crate::commands::natural_sort_key(na).cmp(&crate::commands::natural_sort_key(nb))
    });

    for f in files {
        let item = PublishItem {
            path: f.to_string_lossy().to_string(),
            r#type: item_type.to_string(),
            column: None,
            title: None,
            tags: tags.to_vec(),
            draft,
        };
        sync_item(source_dir, &item, dry_run, existing_index)?;
    }
    Ok(())
}

fn sync_book(
    source_dir: &Path,
    book: &PublishBook,
    dry_run: bool,
    existing_index: &mut HashMap<String, PathBuf>,
) -> Result<()> {
    let src_root = resolve_local_path(&book.source)
        .ok_or_else(|| Error::Other(format!("拆书/专栏目录不存在: {}", book.source)))?;

    let col_dir = source_dir.join("columns").join(&book.slug);
    let col_assets = col_dir.join("assets");
    if !dry_run {
        fs::create_dir_all(&col_assets)?;
    }

    // 读取 00-Meta.md 获取标题、简介、封面
    let meta_path = src_root.join("00-Meta.md");
    let (meta_title, meta_desc, meta_cover) = if meta_path.is_file() {
        let raw = fs::read_to_string(&meta_path)?;
        let parsed = split_frontmatter(&raw);
        (
            fm_str(&parsed.fm, "name").or_else(|| fm_str(&parsed.fm, "title")),
            fm_str(&parsed.fm, "desc").or_else(|| fm_str(&parsed.fm, "description")),
            fm_str(&parsed.fm, "cover"),
        )
    } else {
        (None, None, None)
    };

    let col_title = book
        .title
        .clone()
        .or(meta_title)
        .unwrap_or_else(|| book.slug.clone());
    let col_desc = book
        .description
        .clone()
        .or(meta_desc)
        .unwrap_or_else(|| format!("《{}》专栏全集", col_title));

    // 复制封面
    let mut cover_rel = "assets/cover.png".to_string();
    let src_assets = src_root.join("assets");
    if let Some(mc) = meta_cover {
        let cand = src_root.join(mc.trim_start_matches("./"));
        if cand.is_file() {
            let fname = cand.file_name().and_then(|s| s.to_str()).unwrap_or("cover.jpg");
            cover_rel = format!("assets/{}", fname);
            if !dry_run {
                let _ = fs::copy(&cand, col_assets.join(fname));
            }
        }
    } else {
        for cand_name in ["cover.jpg", "cover.png", "封面.jpg"] {
            let cand = src_assets.join(cand_name);
            if cand.is_file() {
                cover_rel = format!("assets/{}", cand_name);
                if !dry_run {
                    let _ = fs::copy(&cand, col_assets.join(cand_name));
                }
                break;
            }
        }
    }

    // 扫描根目录章节 *.md（跳过 笔记/ 设计/ 00-Meta.md README.md）
    let mut chapter_files: Vec<PathBuf> = fs::read_dir(&src_root)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|s| s.to_str()) == Some("md")
                && !matches!(
                    p.file_name().and_then(|s| s.to_str()),
                    Some("00-Meta.md" | "Meta.md" | "README.md")
                )
        })
        .collect();
    chapter_files.sort_by(|a, b| {
        let na = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let nb = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        crate::commands::natural_sort_key(na).cmp(&crate::commands::natural_sort_key(nb))
    });

    let mut catalog_names: Vec<String> = Vec::new();
    for ch in &chapter_files {
        let fname = ch.file_name().and_then(|s| s.to_str()).unwrap_or("chapter.md").to_string();
        catalog_names.push(fname.clone());
        let item = PublishItem {
            path: ch.to_string_lossy().to_string(),
            r#type: "column".to_string(),
            column: Some(book.slug.clone()),
            title: None,
            tags: book.tags.clone(),
            draft: book.draft,
        };
        sync_item(source_dir, &item, dry_run, existing_index)?;
    }

    let mut readme = String::new();
    readme.push_str("---\n");
    readme.push_str(&format!("title: \"{}\"\n", col_title.replace('"', "\\\"")));
    readme.push_str(&format!("cover: \"{}\"\n", cover_rel));
    readme.push_str("layout: columns\n");
    readme.push_str(&format!("description: \"{}\"\n", col_desc.replace('"', "\\\"")));
    if book.draft {
        readme.push_str("draft: true\n");
    }
    if !book.tags.is_empty() {
        readme.push_str("tags:\n");
        for t in &book.tags {
            readme.push_str(&format!("  - \"{}\"\n", t));
        }
    }
    readme.push_str("catalog:\n");
    for c in &catalog_names {
        readme.push_str(&format!("  - \"{}\"\n", c.replace('"', "\\\"")));
    }
    readme.push_str(&format!(
        "createTime: {}\n",
        Local::now().format("%Y/%m/%d %H:%M:%S")
    ));
    readme.push_str("---\n\n");
    readme.push_str(&format!("# {}\n\n{}\n", col_title, col_desc));

    let readme_path = col_dir.join("README.md");
    if dry_run {
        println!(
            "[dry-run][专栏/拆书] {} ({} 篇) -> {}",
            col_title,
            catalog_names.len(),
            readme_path.display()
        );
    } else {
        fs::write(&readme_path, readme)?;
        println!(
            "✅ [专栏/拆书] 《{}》同步 {} 篇至 {}",
            col_title,
            catalog_names.len(),
            col_dir.display()
        );
    }
    Ok(())
}

fn ensure_manifest_file(manifest_file: &Path) -> Result<String> {
    if manifest_file.exists() {
        Ok(fs::read_to_string(manifest_file)?)
    } else {
        Ok(STARTER_MANIFEST.to_string())
    }
}

fn append_item_to_manifest(manifest_file: &Path, item: &PublishItem) -> Result<()> {
    let mut cur = ensure_manifest_file(manifest_file)?;
    if cur.contains(&item.path) {
        return Ok(());
    }
    let mut block = format!(
        "\n[[items]]\npath = \"{}\"\ntype = \"{}\"\n",
        item.path.replace('"', "\\\""),
        item.r#type
    );
    if let Some(ref col) = item.column {
        block.push_str(&format!("column = \"{}\"\n", col));
    }
    if !item.tags.is_empty() {
        let joined: Vec<String> = item.tags.iter().map(|t| format!("\"{}\"", t)).collect();
        block.push_str(&format!("tags = [{}]\n", joined.join(", ")));
    }
    cur.push_str(&block);
    fs::write(manifest_file, cur)?;
    println!("📝 已记录链接到发布清单: {}", manifest_file.display());
    Ok(())
}

fn append_collection_to_manifest(manifest_file: &Path, col: &PublishCollection) -> Result<()> {
    let mut cur = ensure_manifest_file(manifest_file)?;
    if cur.contains(&col.source) {
        return Ok(());
    }
    let mut block = format!(
        "\n[[collections]]\nslug = \"{}\"\nsource = \"{}\"\nmode = \"{}\"\ninclude_tulu = {}\n",
        col.slug,
        col.source.replace('"', "\\\""),
        col.mode,
        col.include_tulu
    );
    if let Some(ref t) = col.title {
        block.push_str(&format!("title = \"{}\"\n", t.replace('"', "\\\"")));
    }
    cur.push_str(&block);
    fs::write(manifest_file, cur)?;
    println!("📝 已记录合集到发布清单: {}", manifest_file.display());
    Ok(())
}

fn append_book_to_manifest(manifest_file: &Path, book: &PublishBook) -> Result<()> {
    let mut cur = ensure_manifest_file(manifest_file)?;
    if cur.contains(&book.source) {
        return Ok(());
    }
    let mut block = format!(
        "\n[[books]]\nslug = \"{}\"\nsource = \"{}\"\n",
        book.slug,
        book.source.replace('"', "\\\"")
    );
    if let Some(ref t) = book.title {
        block.push_str(&format!("title = \"{}\"\n", t.replace('"', "\\\"")));
    }
    cur.push_str(&block);
    fs::write(manifest_file, cur)?;
    println!("📝 已记录拆书到发布清单: {}", manifest_file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_github_url_and_datetime() {
        let gh = parse_github_url("https://github.com/rixingyike/ai-tools-and-methods/blob/main/图文/01.md")
            .expect("should parse github blob url");
        assert_eq!(gh.owner, "rixingyike");
        assert_eq!(gh.repo, "ai-tools-and-methods");
        assert_eq!(gh.subpath, "图文/01.md");

        assert_eq!(normalize_datetime(Some("2026-12-19 23:25".into())), "2026-12-19 23:25:00");
        assert_eq!(normalize_datetime(Some("2026/12/19".into())), "2026-12-19 12:00:00");
    }

    #[test]
    fn test_publish_tulu_and_article_idempotent() {
        let tmp = std::env::temp_dir().join(format!("rp_pub_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("source");
        let ext_repo = tmp.join("ext");
        fs::create_dir_all(src_dir.join("columns")).unwrap();
        fs::create_dir_all(ext_repo.join("图录/assets")).unwrap();
        fs::create_dir_all(ext_repo.join("图文/assets")).unwrap();

        fs::write(ext_repo.join("图录/assets/pic.jpg"), b"fakejpg").unwrap();
        fs::write(
            ext_repo.join("图录/01-测试图录.md"),
            "---\ndate: \"2026-12-20 10:00\"\n---\n\n# 测试图录标题\n\n第一段测试正文。\n\n![](assets/pic.jpg)\n",
        )
        .unwrap();

        fs::write(ext_repo.join("图文/assets/hero.jpg"), b"fakehero").unwrap();
        fs::write(
            ext_repo.join("图文/01-测试长文.md"),
            "---\ndate: \"2026-12-20 11:00\"\n---\n\n# 测试长文标题\n\n正文内容。\n\n![](assets/hero.jpg)\n",
        )
        .unwrap();

        let opts = PublishOptions {
            urls: vec![ext_repo.to_string_lossy().to_string()],
            kind: "collection".into(),
            slug: Some("demo-col".into()),
            title: Some("测试专题".into()),
            tags: vec!["测试".into()],
            add_to_manifest: true,
            dry_run: false,
            manifest_path: None,
        };
        run_publish(&src_dir.to_string_lossy(), &opts).unwrap();
        // Re-run via publish.toml -> idempotent!
        run_publish(&src_dir.to_string_lossy(), &PublishOptions::default()).unwrap();

        let tweet_files: Vec<_> = fs::read_dir(src_dir.join("tweets/2026/12"))
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
            .collect();
        assert_eq!(tweet_files.len(), 1, "tweet should update idempotently without duplicating");
        assert!(src_dir.join("columns/demo-col/README.md").is_file());
        assert!(src_dir.join("columns/demo-col/01-测试长文.md").is_file());
        assert!(src_dir.join("columns/demo-col/assets/hero.jpg").is_file());
        let _ = fs::remove_dir_all(&tmp);
    }
}
