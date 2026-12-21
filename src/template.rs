//! 模板引擎模块
//!
//! 负责模板的加载和渲染

use crate::config::Config;
use crate::error::{Error, Result};
use crate::plugins;
use crate::post::Post;
use crate::utils::{RuntimePathsBuilder, ThemeTemplates};
use chrono::prelude::*;
use serde_json::Value;
use tera::{Context, Tera};

/// 从 HTML 中移除第一个 h1 标签及其内容（含尾部空白）
fn strip_first_h1(html: &str) -> String {
    if let Some(start) = html.find("<h1") {
        if let Some(end) = html[start..].find("</h1>") {
            let after = start + end + 5;
            let rest = html[after..].trim_start();
            return format!("{}{}", &html[..start], rest);
        }
    }
    html.to_string()
}

/// 模板引擎
pub struct TemplateEngine {
    tera: Tera,
    config: Config,
    content_dir: std::path::PathBuf,
}

impl TemplateEngine {
    /// 将 toml::Value 递归转换为 serde_json::Value
    fn toml_to_json(value: &toml::Value) -> serde_json::Value {
        use serde_json::Value as JsonValue;
        match value {
            toml::Value::String(s) => JsonValue::String(s.clone()),
            toml::Value::Integer(i) => JsonValue::Number((*i).into()),
            toml::Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null),
            toml::Value::Boolean(b) => JsonValue::Bool(*b),
            toml::Value::Datetime(dt) => JsonValue::String(dt.to_string()),
            toml::Value::Array(arr) => {
                let items = arr.iter().map(Self::toml_to_json).collect::<Vec<_>>();
                JsonValue::Array(items)
            }
            toml::Value::Table(table) => {
                let mut map = serde_json::Map::new();
                for (k, v) in table.iter() {
                    map.insert(k.clone(), Self::toml_to_json(v));
                }
                JsonValue::Object(map)
            }
        }
    }
    /// 预处理图标字段，注入 icon_url 和 is_img
    fn process_icon_value(icon: &serde_json::Value) -> (bool, String) {
        if let Some(s) = icon.as_str() {
            let s_trimmed = s.trim();
            let s_lower = s_trimmed.to_lowercase();
            let is_img = s_trimmed.starts_with('/') || s_trimmed.starts_with("http") || 
                         s_lower.ends_with(".png") || s_lower.ends_with(".jpg") || 
                         s_lower.ends_with(".jpeg") || s_lower.ends_with(".svg") || 
                         s_lower.ends_with(".webp") || s_lower.ends_with(".ico");
            
            let mut icon_url = s_trimmed.to_string();
            if is_img && !s_trimmed.starts_with('/') && !s_trimmed.starts_with("http") {
                icon_url = format!("/assets/{}", s_trimmed);
            }
            (is_img, icon_url)
        } else {
            (false, String::new())
        }
    }

    /// 创建新的模板引擎
    pub fn new<P: AsRef<std::path::Path>>(config: Config, content_dir: P) -> Result<Self> {
        // 模板加载策略：磁盘优先（themes/{theme}/templates），若不存在则回退到嵌入模板
        let mut tera = Tera::default();

        let content_dir_buf = content_dir.as_ref().to_path_buf();
        let runtime_paths = RuntimePathsBuilder::new()
            .md_dir(&content_dir_buf)
            .theme_name(config.theme_name())
            .build();
        let templates_dir = runtime_paths.theme_templates_dir;

        // 调试信息：打印模板目录路径
        println!("模板目录路径: {:?}", templates_dir);
        println!("模板目录是否存在: {}", templates_dir.exists());

        let mut loaded_from_disk = false;
        if templates_dir.exists() {
            println!("开始加载模板文件...");
            println!("模板目录内容:");

            // 使用 WalkDir 递归遍历模板目录及其子目录
            let mut template_files = Vec::new();
            for entry in walkdir::WalkDir::new(&templates_dir)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let path = entry.path();
                if path.is_file() {
                    template_files.push(path.to_path_buf());
                }
            }

            // 按文件名排序，确保 base.html 先被加载
            template_files.sort();

            // 先加载 base.html（如果存在）
            if let Some(base_path) = template_files
                .iter()
                .find(|p| p.file_name().unwrap_or_default() == "base.html")
            {
                let rel = match base_path.strip_prefix(&templates_dir) {
                    Ok(p) => p.to_string_lossy().to_string(),
                    Err(_) => "base.html".to_string(),
                };
                println!("优先加载基础模板: {} -> {:?}", rel, base_path);
                let content = std::fs::read_to_string(base_path).map_err(|e| {
                    Error::Other(format!("无法读取模板文件 {:?}: {}", base_path, e))
                })?;
                tera.add_raw_template(&rel, &content)
                    .map_err(|e| Error::Other(format!("注册模板失败 {}: {}", rel, e)))?;
                loaded_from_disk = true;
            }

            // 然后加载其他模板文件
            for path in template_files {
                if path.file_name().unwrap_or_default() == "base.html" {
                    continue; // 已经加载过了
                }

                let rel = match path.strip_prefix(&templates_dir) {
                    Ok(p) => p.to_string_lossy().to_string(),
                    Err(_) => continue,
                };
                println!("加载模板: {} -> {:?}", rel, path);
                let content = std::fs::read_to_string(&path)
                    .map_err(|e| Error::Other(format!("无法读取模板文件 {:?}: {}", path, e)))?;
                tera.add_raw_template(&rel, &content)
                    .map_err(|e| Error::Other(format!("注册模板失败 {}: {}", rel, e)))?;
                loaded_from_disk = true;
            }
            println!("模板文件加载完成");
        }

        if !loaded_from_disk {
            // 回退到编译期打包的默认主题模板
            // 为了让继承链正常工作，将打包的模板名称归一化为相对名称（去掉 themes/<theme>/templates/ 前缀）
            let theme_prefix = format!("themes/{}/templates/", config.theme_name());
            let default_prefix = "themes/default/templates/";
            for path in ThemeTemplates::iter() {
                let name = path.as_ref();
                if let Some(file) = ThemeTemplates::get(name) {
                    let content = match std::str::from_utf8(file.data.as_ref()) {
                        Ok(s) => s,
                        Err(e) => {
                            return Err(Error::Other(format!(
                                "模板文件 UTF-8 解析失败: {}: {}",
                                name, e
                            )));
                        }
                    };
                    // 归一化名称
                    let rel_name = if let Some(stripped) = name.strip_prefix(&theme_prefix) {
                        stripped.to_string()
                    } else if let Some(stripped) = name.strip_prefix(default_prefix) {
                        stripped.to_string()
                    } else {
                        // 已经是相对名称或其他情况
                        name.to_string()
                    };
                    tera.add_raw_template(&rel_name, content)
                        .map_err(|e| Error::Other(format!("注册模板失败 {}: {}", rel_name, e)))?;
                }
            }
        }
        // 构建继承链以确保 extends/include 等在运行时可用
        if let Err(e) = tera.build_inheritance_chains() {
            return Err(Error::Other(format!("模板继承链构建失败: {}", e)));
        }

        Ok(TemplateEngine {
            tera,
            config,
            content_dir: content_dir.as_ref().to_path_buf(),
        })
    }

    /// 创建基础上下文
    pub fn create_base_context(&self) -> Context {
        use serde_json::Value as JsonValue;

        let mut context = Context::new();

        // 创建合并的站点配置
        let mut site_config = serde_json::Map::new();

        // 插入基本的站点配置
        if let toml::Value::Table(site_table) = &self.config.site() {
            for (key, value) in site_table {
                // 将toml::Value转换为serde_json::Value
                let json_value = match value {
                    toml::Value::String(s) => JsonValue::String(s.clone()),
                    toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                    toml::Value::Float(f) => JsonValue::Number(
                        serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                    ),
                    toml::Value::Boolean(b) => JsonValue::Bool(*b),
                    toml::Value::Array(arr) => {
                        let json_arr: Vec<JsonValue> = arr
                            .iter()
                            .map(|v| match v {
                                toml::Value::String(s) => JsonValue::String(s.clone()),
                                toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                                toml::Value::Float(f) => JsonValue::Number(
                                    serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                                ),
                                toml::Value::Boolean(b) => JsonValue::Bool(*b),
                                _ => JsonValue::Null,
                            })
                            .collect();
                        JsonValue::Array(json_arr)
                    }
                    toml::Value::Table(table) => {
                        let mut json_map = serde_json::Map::new();
                        for (k, v) in table {
                            let json_v = match v {
                                toml::Value::String(s) => JsonValue::String(s.clone()),
                                toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                                toml::Value::Float(f) => JsonValue::Number(
                                    serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                                ),
                                toml::Value::Boolean(b) => JsonValue::Bool(*b),
                                _ => JsonValue::Null,
                            };
                            json_map.insert(k.clone(), json_v);
                        }
                        JsonValue::Object(json_map)
                    }
                    _ => JsonValue::Null,
                };
                site_config.insert(key.clone(), json_value);
            }
        }

        // 合并作者配置到site.author
        if let Some(author) = self.config.data.get("author") {
            if let toml::Value::Table(author_table) = author {
                let mut author_config = serde_json::Map::new();
                for (key, value) in author_table {
                    let json_value = match value {
                        toml::Value::String(s) => JsonValue::String(s.clone()),
                        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                        toml::Value::Float(f) => JsonValue::Number(
                            serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                        ),
                        toml::Value::Boolean(b) => JsonValue::Bool(*b),
                        _ => JsonValue::Null,
                    };
                    author_config.insert(key.clone(), json_value);
                }
                site_config.insert("author".to_string(), JsonValue::Object(author_config));
            }
        }

        // 合并社交链接配置到site.social
        if let Some(social) = self.config.data.get("social") {
            if let toml::Value::Table(social_table) = social {
                let mut social_config = serde_json::Map::new();
                for (key, value) in social_table {
                    let json_value = match value {
                        toml::Value::String(s) => JsonValue::String(s.clone()),
                        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                        toml::Value::Float(f) => JsonValue::Number(
                            serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                        ),
                        toml::Value::Boolean(b) => JsonValue::Bool(*b),
                        _ => JsonValue::Null,
                    };
                    social_config.insert(key.clone(), json_value);
                }
                site_config.insert("social".to_string(), JsonValue::Object(social_config));
            }
        }

        // 合并首页配置到site.homepage
        if let Some(homepage) = self.config.data.get("homepage") {
            if let toml::Value::Table(homepage_table) = homepage {
                let mut homepage_config = serde_json::Map::new();
                for (key, value) in homepage_table {
                    let json_value = match value {
                        toml::Value::String(s) => JsonValue::String(s.clone()),
                        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                        toml::Value::Float(f) => JsonValue::Number(
                            serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                        ),
                        toml::Value::Boolean(b) => JsonValue::Bool(*b),
                        _ => JsonValue::Null,
                    };
                    homepage_config.insert(key.clone(), json_value);
                }
                site_config.insert("homepage".to_string(), JsonValue::Object(homepage_config));
            }
        }

        // 合并广告配置到site.ads（支持嵌套，如 ads.google）
        if let Some(ads) = self.config.data.get("ads") {
            if let toml::Value::Table(ads_table) = ads {
                let mut ads_config = serde_json::Map::new();
                for (key, value) in ads_table {
                    let json_value = match value {
                        toml::Value::String(s) => JsonValue::String(s.clone()),
                        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
                        toml::Value::Float(f) => JsonValue::Number(
                            serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into()),
                        ),
                        toml::Value::Boolean(b) => JsonValue::Bool(*b),
                        toml::Value::Table(_) | toml::Value::Array(_) => Self::toml_to_json(value),
                        _ => JsonValue::Null,
                    };
                    ads_config.insert(key.clone(), json_value);
                }
                site_config.insert("ads".to_string(), JsonValue::Object(ads_config));
            }
        }

        // 合并菜单配置到 site.menu，并按 weight 排序 main 菜单
        if let Some(menu) = self.config.data.get("menu") {
            if let toml::Value::Table(menu_table) = menu {
                if let Some(toml::Value::Array(main_arr)) = menu_table.get("main") {
                    let mut main_items: Vec<JsonValue> = Vec::new();
                    for item in main_arr {
                        if let toml::Value::Table(tbl) = item {
                            let name = tbl
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let url = tbl
                                .get("url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let weight = tbl
                                .get("weight")
                                .and_then(|v| v.as_integer())
                                .unwrap_or(i64::MAX);
                            let mut map = serde_json::Map::new();
                            map.insert("name".to_string(), JsonValue::String(name));
                            map.insert("url".to_string(), JsonValue::String(url));
                            map.insert("weight".to_string(), JsonValue::Number(weight.into()));
                            main_items.push(JsonValue::Object(map));
                        }
                    }
                    // 按 weight 升序排序
                    main_items.sort_by(|a, b| {
                        let wa = a
                            .as_object()
                            .and_then(|m| m.get("weight"))
                            .and_then(|v| v.as_i64())
                            .unwrap_or(i64::MAX);
                        let wb = b
                            .as_object()
                            .and_then(|m| m.get("weight"))
                            .and_then(|v| v.as_i64())
                            .unwrap_or(i64::MAX);
                        wa.cmp(&wb)
                    });
                    let mut menu_obj = serde_json::Map::new();
                    menu_obj.insert("main".to_string(), JsonValue::Array(main_items));
                    site_config.insert("menu".to_string(), JsonValue::Object(menu_obj));
                } else {
                    // 非预期结构时直接递归转换
                    site_config.insert("menu".to_string(), Self::toml_to_json(menu));
                }
            } else {
                site_config.insert("menu".to_string(), Self::toml_to_json(menu));
            }
        }

        // 如果存在 build.toml（优先项目根，其次 md_dir），则读取其中的 sidebar 数据并注入 site.sidebar
        let build_path = {
            let root = std::path::PathBuf::from("build.toml");
            if root.exists() {
                root
            } else {
                self.content_dir.join("build.toml")
            }
        };
        if build_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&build_path) {
                if let Ok(build_value) = content.parse::<toml::Value>() {
                    if let Some(sidebar_value) = build_value.get("sidebar") {
                        let sidebar_json = Self::toml_to_json(sidebar_value);
                        if let JsonValue::Object(obj) = sidebar_json {
                            site_config.insert("sidebar".to_string(), JsonValue::Object(obj));
                        } else {
                            site_config.insert("sidebar".to_string(), sidebar_json);
                        }
                    }
                }
            }
        }

        // 合并功能开关到 site.features
        if let Some(features) = self.config.data.get("features") {
            site_config.insert("features".to_string(), Self::toml_to_json(features));
        }

        // 合并 Analytics 配置到 site.analytics
        if let Some(analytics) = self.config.data.get("analytics") {
            site_config.insert("analytics".to_string(), Self::toml_to_json(analytics));
        }

        // 合并评论（giscus）配置到 site.comments
        if let Some(comments) = self.config.data.get("comments") {
            site_config.insert("comments".to_string(), Self::toml_to_json(comments));
        }

        // 合并分类法配置到 site.taxonomies 与顶级 taxonomies 变量
        let tax_map = self.config.taxonomies_config().to_json_map();
        site_config.insert("taxonomies".to_string(), JsonValue::Object(tax_map.clone()));
        context.insert("taxonomies", &JsonValue::Object(tax_map));

        // 插入合并后的站点配置
        // 保障 site.domain 存在：若未配置则回退 base_url 或空串
        if !site_config.contains_key("domain") {
            let domain_fallback = self
                .config
                .data
                .get("site")
                .and_then(|v| v.get("base_url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            site_config.insert("domain".to_string(), JsonValue::String(domain_fallback));
        }
        context.insert("site", &JsonValue::Object(site_config));

        // 插入当前时间
        let now = Utc::now();
        context.insert("now", &now);

        // 检测 Pushpen 环境变量
        let is_pushpen = std::env::var("dev").map(|v| v == "pushpen").unwrap_or(false);
        context.insert("is_pushpen", &is_pushpen);

        // 插入是否为开发或测试域名标识（包含开发服务器运行模式）
        let is_serve_mode = std::env::var("RUSTPRESS_SERVE_MODE").map(|v| v == "1").unwrap_or(false);
        let is_dev_domain = self.config.is_dev_or_test_domain() || is_serve_mode;
        context.insert("is_dev_domain", &is_dev_domain);

        context
    }

    /// 渲染首页（第1页）
    pub fn render_index(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 倒序排列：按日期降序（最新的在前）
        let mut sorted_posts: Vec<&Post> = posts.iter().collect();
        sorted_posts.sort_by(|a, b| {
            let date_a = a.date().unwrap_or("");
            let date_b = b.date().unwrap_or("");
            date_b.cmp(date_a) // 降序排列，最新的在前
        });

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 首页显示最新文章，不一定是满页
        // 只显示最新的posts_per_page篇文章
        let page_posts: Vec<Value> = sorted_posts
            .iter()
            .take(posts_per_page)
            .map(|p| p.data.clone())
            .collect();

        // 首页不显示页码，显示为"最新"
        context.insert("posts", &page_posts);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);
        context.insert("current_page", &0); // 0表示"最新"页
        context.insert("total_pages", &total_pages);
        // 范围显示：只有一页时为第1到N条
        let start_display = if sorted_posts.is_empty() { 0 } else { 1 };
        let end_display = std::cmp::min(posts_per_page, sorted_posts.len());
        context.insert("start_index", &start_display);
        context.insert("end_index", &end_display);

        // 导航逻辑：单页没有上一页/下一页
        context.insert("has_previous_page", &false);
        context.insert("has_next_page", &false);

        self.tera
            .render("index.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染 Home（第1页，含 home.md 内容与导航）
    pub fn render_home(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 倒序排列：按日期降序（最新的在前）
        let mut sorted_posts: Vec<&Post> = posts.iter().collect();
        sorted_posts.sort_by(|a, b| {
            let date_a = a.date().unwrap_or("");
            let date_b = b.date().unwrap_or("");
            date_b.cmp(date_a)
        });

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 首页显示最新文章
        let page_posts: Vec<Value> = sorted_posts
            .iter()
            .take(posts_per_page)
            .map(|p| p.data.clone())
            .collect();

        // 基础上下文
        context.insert("posts", &page_posts);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);
        context.insert("current_page", &0);
        context.insert("total_pages", &total_pages);
        let start_display = if sorted_posts.is_empty() { 0 } else { 1 };
        let end_display = std::cmp::min(posts_per_page, sorted_posts.len());
        context.insert("start_index", &start_display);
        context.insert("end_index", &end_display);
        context.insert("has_previous_page", &false);
        context.insert("has_next_page", &false);

        // 读取并解析 home.md，注入页面内容与 frontmatter（home_navs）
        let possible_home_paths = [self.content_dir.join("home.md"), self.content_dir.join("source/home.md"), std::path::PathBuf::from("source/home.md")];
        let mut home_path_obj = None;
        for p in &possible_home_paths { if p.exists() { home_path_obj = Some(p.clone()); break; } }
        if let Some(path) = home_path_obj {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(Some(home_data)) = crate::post::PostParser::parse_file_content(&content, &path, &self.content_dir) {
                    context.insert("page", &home_data);
                    if let Some(page_content) = home_data.get("content") { context.insert("page_content", page_content); }
                    if let Some(navs) = home_data.get("home_navs") { context.insert("home_navs", navs); }
                }
            }
        }

        self.tera
            .render("home.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染首页分页页面
    pub fn render_index_page(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
        page: usize,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 倒序排列：按日期降序（最新的在前）
        let mut sorted_posts: Vec<&Post> = posts.iter().collect();
        sorted_posts.sort_by(|a, b| {
            let date_a = a.date().unwrap_or("");
            let date_b = b.date().unwrap_or("");
            date_b.cmp(date_a) // 降序排列，最新的在前
        });

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 验证页码
        if page < 1 || page > total_pages {
            return Err(Error::Other(format!(
                "无效的页码: {}，总页数: {}",
                page, total_pages
            )));
        }

        // 计算分页范围（倒分页，余数放到首页）：
        // page=1（最旧）总是满 posts_per_page 条；page=total_pages（最新）可能是余数 r 条
        let total_posts = sorted_posts.len();
        let start_index = total_posts.saturating_sub(page * posts_per_page);
        let end_index = std::cmp::min(
            total_posts.saturating_sub((page - 1) * posts_per_page),
            total_posts,
        );

        // 获取当前页的文章
        let page_posts: Vec<Value> = sorted_posts[start_index..end_index]
            .iter()
            .map(|p| p.data.clone())
            .collect();

        context.insert("posts", &page_posts);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);
        context.insert("current_page", &page);
        context.insert("total_pages", &total_pages);
        // 范围显示（按最旧为1编号）：
        // 对于按日期降序的列表，显示区间需转换为升序编号：
        // 最小显示 = total_posts - end_index + 1；最大显示 = total_posts - start_index
        let start_display = if sorted_posts.is_empty() {
            0
        } else {
            total_posts.saturating_sub(end_index) + 1
        };
        let end_display = if sorted_posts.is_empty() {
            0
        } else {
            total_posts.saturating_sub(start_index)
        };
        context.insert("start_index", &start_display);
        context.insert("end_index", &end_display);

        // 导航逻辑（倒分页）：
        // 第1页（最旧）：上一页到更“新”的第2页；下一页不可用
        // 中间页：上一页到更“新”的页（页码更大）；下一页到更“旧”的页（页码更小）
        // 最大页（最新）：上一页不可用；下一页到更“旧”的第(total_pages-1)页
        context.insert("has_previous_page", &(page < total_pages)); // 左边（上一页）指向更新内容
        context.insert("has_next_page", &(page > 1)); // 右边（下一页）指向更旧内容

        self.tera
            .render("index.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染 Home 分页页面（倒分页，含 home.md 导航与内容）
    pub fn render_home_page(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
        page: usize,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 倒序排列：按日期降序（最新的在前）
        let mut sorted_posts: Vec<&Post> = posts.iter().collect();
        sorted_posts.sort_by(|a, b| {
            let date_a = a.date().unwrap_or("");
            let date_b = b.date().unwrap_or("");
            date_b.cmp(date_a)
        });

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 验证页码
        if total_pages > 0 && (page < 1 || page > total_pages) {
            return Err(Error::Other(format!(
                "无效的页码: {}，总页数: {}",
                page, total_pages
            )));
        }

        // 计算分页范围（倒分页，余数在最新一页）：
        let total_posts = sorted_posts.len();
        let start_index = total_posts.saturating_sub(page * posts_per_page);
        let end_index = std::cmp::min(
            total_posts.saturating_sub((page - 1) * posts_per_page),
            total_posts,
        );

        let page_posts: Vec<Value> = sorted_posts[start_index..end_index]
            .iter()
            .map(|p| p.data.clone())
            .collect();

        // 基础上下文
        context.insert("posts", &page_posts);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);
        context.insert("current_page", &page);
        context.insert("total_pages", &total_pages);
        
        let start_display = if sorted_posts.is_empty() {
            0
        } else {
            total_posts.saturating_sub(end_index) + 1
        };
        let end_display = if sorted_posts.is_empty() {
            0
        } else {
            total_posts.saturating_sub(start_index)
        };
        
        context.insert("start_index", &start_display);
        context.insert("end_index", &end_display);
        context.insert("has_previous_page", &(page < total_pages));
        context.insert("has_next_page", &(page > 1));

        // 读取并解析 home.md 或 README.md，注入页面内容与 frontmatter（home_navs）
        let possible_home_paths = [
            self.content_dir.join("README.md"),
            self.content_dir.join("home.md"),
            self.content_dir.join("source/README.md"),
            self.content_dir.join("source/home.md"),
            std::path::PathBuf::from("source/README.md"),
            std::path::PathBuf::from("source/home.md"),
        ];
        let mut home_path_obj = None;
        for p in &possible_home_paths { if p.exists() { home_path_obj = Some(p.clone()); break; } }
        if let Some(path) = home_path_obj {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(Some(home_data)) = crate::post::PostParser::parse_file_content(&content, &path, &self.content_dir) {
                    context.insert("page", &home_data);
                    if let Some(page_content) = home_data.get("content") { context.insert("page_content", page_content); }
                    if let Some(navs) = home_data.get("home_navs") { context.insert("home_navs", navs); }
                }
            }
        }

        self.tera
            .render("home.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染文章页面
    pub fn render_post(&self, post: &Post, all_posts: &[Post]) -> Result<String> {
        let mut context = self.create_base_context();
        // 仅在非文档/书籍/项目类文章详情页内容末尾追加广告小字
        let mut page = post.data.clone();
        if let Some(icon) = page.get("icon") {
            let (is_img, icon_url) = Self::process_icon_value(icon);
            if let Some(obj) = page.as_object_mut() {
                obj.insert("icon_url".to_string(), Value::String(icon_url));
                obj.insert("is_img".to_string(), Value::Bool(is_img));
            }
        }
        context.insert("page", &page);

        // 计算相关文章
        let related_posts = self.calculate_related_posts(post, all_posts);
        context.insert("related_posts", &related_posts);

        // 调用插件处理上下文（linkme 自动收集）
        plugins::run_post_render_hooks(&self.config, &mut context)?;

        // 根据 layout 字段选择模板
        let binding = "post.html".to_string();
        let original_layout = page
            .get("layout")
            .and_then(|v| v.as_str());
        let mut target_layout = original_layout;

        // 智能自动探测：若是著作子目录的 README.md，自动应用 work 布局
        if target_layout.is_none() {
            let cats = post.categories();
            if cats.len() == 2 && cats[0] == "works" && post.slug() == Some("index") {
                target_layout = Some("work");
            }
        }

        // 处理特殊布局的数据注入
        if let Some(layout) = target_layout {
            match layout {
                "projects" => {
                    let projects = self.get_project_posts(all_posts);
                    context.insert("projects", &projects);
                }
                "docs" => {
                    let docs = self.get_doc_books(all_posts);
                    context.insert("docs", &docs);
                }
                "doc" | "doc-item" | "doc_item" => {
                    // 为 doc / doc-item 布局注入侧边栏：获取同书/专栏的文章
                    let current_cats = post.categories();
                    let mut book_display_name = "Docs".to_string();
                    let mut sidebar_pages = Vec::new();

                     if current_cats.first().map(|c| c == "docs" || c == "columns").unwrap_or(false) && current_cats.len() >= 2 {
                        let book_id = &current_cats[1];
                        let mut all_book_posts: Vec<&Post> = all_posts.iter()
                            .filter(|p| {
                                let cats = p.categories();
                                cats.len() >= 2 && (cats[0] == "docs" || cats[0] == "columns") && cats[1] == *book_id
                            })
                            .collect();
                        
                        // 寻找书籍首页 (README.md -> index) 以获取书籍名称
                        let index_post = all_book_posts.iter().find(|p| p.slug() == Some("index"));
                        book_display_name = index_post.and_then(|p| p.title()).unwrap_or(book_id).to_string();
                        
                        let mut catalog_order: Vec<(String, usize, String, bool)> = Vec::new();
                        let mut has_catalog = false;
                        if let Some(index_post) = index_post {
                            if let Some(catalog) = index_post.data.get("catalog").and_then(|v| v.as_array()) {
                                let mut current_indices: Vec<usize> = Vec::new();
                                for v in catalog {
                                    if let Some(s) = v.as_str() {
                                        let trimmed = s.trim_start();
                                        let indent = s.len() - trimmed.len();
                                        let is_group = !trimmed.ends_with(".md");

                                        if is_group {
                                            catalog_order.push((trimmed.to_string(), indent, "".to_string(), true));
                                        } else {
                                            if indent >= current_indices.len() {
                                                while current_indices.len() <= indent {
                                                    current_indices.push(1);
                                                }
                                            } else {
                                                current_indices.truncate(indent + 1);
                                                if let Some(val) = current_indices.last_mut() {
                                                    *val += 1;
                                                }
                                            }
                                            let num_str: String = current_indices.iter()
                                                .map(|x| x.to_string())
                                                .collect::<Vec<String>>()
                                                .join(".");
                                                
                                            catalog_order.push((trimmed.to_string(), indent, num_str, false));
                                        }
                                    }
                                }
                                has_catalog = !catalog_order.is_empty();
                            }
                        }

                        let mut ordered_book_posts: Vec<&Post> = Vec::new();
                        if has_catalog {
                            let mut sidebar_list: Vec<Value> = Vec::new();
                            for (item_name, indent, num_str, is_group) in &catalog_order {
                                if *is_group {
                                    let mut obj = serde_json::Map::new();
                                    obj.insert("is_group".to_string(), Value::Bool(true));
                                    obj.insert("title".to_string(), Value::String(item_name.clone()));
                                    obj.insert("level".to_string(), Value::Number((*indent).into()));
                                    sidebar_list.push(Value::Object(obj));
                                } else if let Some(p) = all_book_posts.iter().find(|p| {
                                    p.data.get("file_name").and_then(|v| v.as_str()) == Some(item_name.as_str())
                                }) {
                                    if p.slug() != Some("index") {
                                        let mut data = p.data.clone();
                                        if let Some(obj) = data.as_object_mut() {
                                            obj.insert("level".to_string(), Value::Number((*indent).into()));
                                            obj.insert("catalog_num".to_string(), Value::String(num_str.clone()));
                                            obj.insert("is_group".to_string(), Value::Bool(false));
                                        }
                                        sidebar_list.push(data);
                                        ordered_book_posts.push(p);
                                    }
                                }
                            }

                            // 补齐未在 catalog 中声明的文章
                            for p in &all_book_posts {
                                if p.slug() == Some("index") { continue; }
                                let f_name = p.data.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
                                let already_in = sidebar_list.iter().any(|item| {
                                    item.get("file_name").and_then(|v| v.as_str()) == Some(f_name)
                                });
                                if !already_in {
                                    let mut data = p.data.clone();
                                    if let Some(obj) = data.as_object_mut() {
                                        obj.insert("level".to_string(), Value::Number(0.into()));
                                        obj.insert("is_group".to_string(), Value::Bool(false));
                                    }
                                    sidebar_list.push(data);
                                    ordered_book_posts.push(p);
                                }
                            }
                            sidebar_pages = sidebar_list;
                        } else {
                            // 排序逻辑：自然数字排序 > weight > 日期
                            all_book_posts.sort_by(|a, b| {
                                let na = Self::natural_sort_key(a.title().unwrap_or(""));
                                let nb = Self::natural_sort_key(b.title().unwrap_or(""));
                                if na != nb {
                                    na.cmp(&nb)
                                } else {
                                    let wa = a.data.get("weight").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
                                    let wb = b.data.get("weight").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
                                    if wa != wb {
                                        wa.cmp(&wb)
                                    } else {
                                        let da = a.date().unwrap_or("");
                                        let db = b.date().unwrap_or("");
                                        da.cmp(db)
                                    }
                                }
                            });

                            // 准备侧边栏数据并注入层级信息
                            sidebar_pages = all_book_posts.iter()
                                .filter(|p| p.slug() != Some("index"))
                                .map(|p| {
                                    let mut data = p.data.clone();
                                    let title = p.title().unwrap_or("");
                                    let sort_key = Self::natural_sort_key(title);
                                    let level = if sort_key.first() == Some(&i64::MAX) { 0 } else { sort_key.len().saturating_sub(1) };
                                    if let Some(obj) = data.as_object_mut() {
                                        obj.insert("level".to_string(), Value::Number(level.into()));
                                        obj.insert("is_group".to_string(), Value::Bool(false));
                                    }
                                    data
                                })
                                .collect();
                            ordered_book_posts = all_book_posts.iter().filter(|p| p.slug() != Some("index")).cloned().collect();
                        }

                        // 注入当前文章的上一篇与下一篇对象
                        if let Some(curr_idx) = ordered_book_posts.iter().position(|p| p.url() == post.url()) {
                            if curr_idx > 0 {
                                context.insert("prev_post", &ordered_book_posts[curr_idx - 1].data);
                            }
                            if curr_idx + 1 < ordered_book_posts.len() {
                                context.insert("next_post", &ordered_book_posts[curr_idx + 1].data);
                            }
                        }

                        // 如果当前渲染的是书籍首页，自动生成目录内容
                        if post.slug() == Some("index") {
                            let mut toc_html = String::from(r#"
<div class="book-toc mt-4">
  <h2 class="text-xl font-bold text-gray-900 mb-2 flex items-center">
    <svg class="w-5 h-5 mr-2 text-primary-600" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 6.253v13m0-13C10.832 5.477 9.246 5 7.5 5S4.168 5.477 3 6.253v13C4.168 18.477 5.754 18 7.5 18s3.332.477 4.5 1.253m0-13C13.168 5.477 14.754 5 16.5 5c1.747 0 3.332.477 4.5 1.253v13C19.832 18.477 18.247 18 16.5 18c-1.746 0-3.332.477-4.5 1.253" />
    </svg>
    章节目录
  </h2>
  <div class="space-y-1">
"#);
                            
                            for p_val in &sidebar_pages {
                                let title = p_val.get("title").and_then(|v| v.as_str()).unwrap_or("无标题");
                                let url = p_val.get("url").and_then(|v| v.as_str()).unwrap_or("#");
                                let desc = p_val.get("description").and_then(|v| v.as_str()).unwrap_or("");
                                let level = p_val.get("level").and_then(|v| v.as_u64()).unwrap_or(0);
                                let is_grp = p_val.get("is_group").and_then(|v| v.as_bool()).unwrap_or(false);
                                let indent = level * 12;

                                if is_grp {
                                    toc_html.push_str(&format!(r#"
    <div class="pt-4 pb-1 text-sm font-bold text-moss-ink border-b border-gray-100 uppercase tracking-wider select-none" style="margin-left: {}px">
      {}
    </div>
"#, indent, title));
                                } else {
                                    toc_html.push_str(&format!(r#"
    <a href="{}" class="group block p-2 bg-air-bg rounded-none border border-transparent hover:border-cyber-mint hover:bg-flat-white transition-all" style="margin-left: {}px">
      <div class="flex items-center justify-between">
        <div class="flex-1">
          <h3 class="font-bold text-moss-ink group-hover:text-cyber-mint transition-colors text-sm">{}</h3>
          <p class="text-xs text-mist-green mt-0.5 line-clamp-1">{}</p>
        </div>
        <svg class="w-4 h-4 text-sage-line/30 group-hover:text-cyber-mint transform group-hover:translate-x-1 transition-all" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
        </svg>
      </div>
    </a>
"#, url, indent, title, desc));
                                }
                            }
                            
                            toc_html.push_str(r#"
  </div>
</div>
"#);
                            
                            if let Some(content) = post.content() {
                                context.insert("page_content", &format!("{}{}", strip_first_h1(content), toc_html));
                            }
                        } else {
                            // 书籍章节默认切换到 doc-item 模板，并注入正文以避免 Tera 默认对 page.content 的二次转义行为
                            target_layout = Some("doc-item");
                            if let Some(content) = post.content() {
                                context.insert("page_content", &strip_first_h1(content));
                            }
                        }
                    } else {
                        // 兜底处理：如果不属于任何书籍，也必须注入 page_content
                        if let Some(content) = post.content() {
                            context.insert("page_content", &strip_first_h1(content));
                        }
                    }

                    context.insert("book_pages", &sidebar_pages);
                    context.insert("book_name", &book_display_name);
                }
                "about" | "friends" => {
                    // 注入正文内容供模板中的 page_content 使用
                    if let Some(content) = post.content() {
                        context.insert("page_content", content);
                    }
                    if layout == "friends" {
                        // 从所有 posts 中收集 layout: friend 的页面作为友链列表，按 weight 正序排列
                        let mut friend_posts: Vec<Value> = all_posts.iter()
                            .filter(|p| p.data.get("layout").and_then(|v| v.as_str()) == Some("friend"))
                            .map(|p| p.data.clone())
                            .collect();
                        friend_posts.sort_by(|a, b| {
                            let wa = a.get("weight").and_then(|v| v.as_i64()).unwrap_or(0);
                            let wb = b.get("weight").and_then(|v| v.as_i64()).unwrap_or(0);
                            wa.cmp(&wb)
                        });
                        context.insert("friends", &friend_posts);
                    }
                    if layout == "about" {
                        // 注入统计数据供 about.html 统计模块使用
                        let posts_json: Vec<Value> = all_posts.iter().map(|p| p.data.clone()).collect();
                        context.insert("posts", &posts_json);
                        
                        let all_tags = crate::post::PostParser::collect_tags(all_posts);
                        context.insert("all_tags", &all_tags);
                        
                        let all_categories = crate::post::PostParser::generate_hierarchical_categories(all_posts);
                        context.insert("all_categories", &all_categories);
                    }
                }
                "columns" => {
                    // 判断是否为专栏列表页（根目录 s.md）还是单个专栏页（s/1/README.md）
                    let cats = post.categories();
                    if cats.is_empty() || (cats.len() == 1 && (cats[0] == "columns" || cats[0] == "column")) {
                        // 专栏列表页：注入所有专栏
                        let columns_list = self.get_columns(all_posts);
                        context.insert("columns", &columns_list);
                        context.insert("active_tag", "全部");
                        context.insert("columns_count", &columns_list.len());

                        // 收集所有的唯一标签
                        let mut unique_tags = std::collections::HashSet::new();
                        for col in &columns_list {
                            if let Some(tags) = col.get("tags").and_then(|v| v.as_array()) {
                                for tag in tags {
                                    if let Some(tag_str) = tag.as_str() {
                                        unique_tags.insert(tag_str.to_string());
                                    }
                                }
                            }
                        }
                        let mut sorted_all_tags: Vec<String> = unique_tags.into_iter().collect();
                        sorted_all_tags.sort();
                        context.insert("unique_tags", &sorted_all_tags);
                    } else {
                        // 单个专栏页：注入专栏文章目录
                        let col_cats = post.categories();
                        if col_cats.first().map(|c| c == "columns" || c == "column").unwrap_or(false) && col_cats.len() >= 2 {
                            let col_id = &col_cats[1];
                            let mut cat_posts: Vec<&Post> = all_posts.iter()
                                .filter(|p| {
                                    let c = p.categories();
                                    c.len() >= 2 && (c[0] == "columns" || c[0] == "column") && c[1] == *col_id && p.slug() != Some("index")
                                })
                                .collect();

                            // 尝试寻找该专栏的 README.md 里的 catalog 排序
                            let readme_post = all_posts.iter().find(|p| {
                                let c = p.categories();
                                c.len() >= 2 && (c[0] == "columns" || c[0] == "column") && c[1] == *col_id && p.slug() == Some("index")
                            });

                            if let Some(readme) = readme_post {
                                if let Some(catalog) = readme.data.get("catalog").and_then(|v| v.as_array()) {
                                    let mut cat_json: Vec<Value> = Vec::new();
                                    let mut current_indices: Vec<usize> = Vec::new();
                                    for v in catalog {
                                        if let Some(s) = v.as_str() {
                                            let trimmed = s.trim_start();
                                            let indent = s.len() - trimmed.len();
                                            let is_group = !trimmed.ends_with(".md");

                                            if is_group {
                                                let mut obj = serde_json::Map::new();
                                                obj.insert("is_group".to_string(), Value::Bool(true));
                                                obj.insert("title".to_string(), Value::String(trimmed.to_string()));
                                                obj.insert("indent_level".to_string(), Value::from(indent));
                                                cat_json.push(Value::Object(obj));
                                            } else {
                                                if indent >= current_indices.len() {
                                                    while current_indices.len() <= indent {
                                                        current_indices.push(1);
                                                    }
                                                } else {
                                                    current_indices.truncate(indent + 1);
                                                    if let Some(val) = current_indices.last_mut() {
                                                        *val += 1;
                                                    }
                                                }
                                                let num_str: String = current_indices.iter()
                                                    .map(|x| x.to_string())
                                                    .collect::<Vec<String>>()
                                                    .join(".");

                                                if let Some(p) = cat_posts.iter().find(|p| {
                                                    p.data.get("file_name").and_then(|v| v.as_str()) == Some(trimmed)
                                                }) {
                                                    let mut p_data = p.data.clone();
                                                    if let Value::Object(ref mut map) = p_data {
                                                        map.insert("indent_level".to_string(), Value::from(indent));
                                                        map.insert("catalog_num".to_string(), Value::from(num_str));
                                                        map.insert("is_group".to_string(), Value::Bool(false));
                                                    }
                                                    cat_json.push(p_data);
                                                }
                                            }
                                        }
                                    }

                                    // 补齐未在 catalog 声明的文章
                                    for p in &cat_posts {
                                        let f_name = p.data.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
                                        let already_in = cat_json.iter().any(|item| {
                                            item.get("file_name").and_then(|v| v.as_str()) == Some(f_name)
                                        });
                                        if !already_in {
                                            let mut p_data = p.data.clone();
                                            if let Value::Object(ref mut map) = p_data {
                                                map.insert("indent_level".to_string(), Value::from(0));
                                                map.insert("is_group".to_string(), Value::Bool(false));
                                            }
                                            cat_json.push(p_data);
                                        }
                                    }

                                    context.insert("column_posts", &cat_json);
                                } else {
                                    cat_posts.sort_by(|a, b| {
                                        let na = a.slug().unwrap_or("");
                                        let nb = b.slug().unwrap_or("");
                                        na.cmp(nb)
                                    });
                                    let cat_json: Vec<Value> = cat_posts.iter().map(|p| {
                                        let mut d = p.data.clone();
                                        if let Value::Object(ref mut map) = d {
                                            map.insert("is_group".to_string(), Value::Bool(false));
                                        }
                                        d
                                    }).collect();
                                    context.insert("column_posts", &cat_json);
                                }
                            } else {
                                cat_posts.sort_by(|a, b| {
                                    let na = a.slug().unwrap_or("");
                                    let nb = b.slug().unwrap_or("");
                                    na.cmp(nb)
                                });
                                let cat_json: Vec<Value> = cat_posts.iter().map(|p| {
                                    let mut d = p.data.clone();
                                    if let Value::Object(ref mut map) = d {
                                        map.insert("is_group".to_string(), Value::Bool(false));
                                    }
                                    d
                                }).collect();
                                context.insert("column_posts", &cat_json);
                            }
                        }
                    }
                    if let Some(content) = post.content() {
                        context.insert("page_content", &strip_first_h1(content));
                    }
                }

                "works" => {
                    // 动态收集 works 目录下的著作文章（即分类为 works 或 work，且布局为 work）
                    let mut works_list: Vec<&Post> = all_posts.iter()
                        .filter(|p| {
                            let c = p.categories();
                            c.len() == 1 && (c[0] == "works" || c[0] == "work") && p.data.get("layout").and_then(|v| v.as_str()) == Some("work")
                        })
                        .collect();

                    // 按出版年份降序排列（新出版的在上）
                    works_list.sort_by(|a, b| {
                        let a_year = a.data.get("year").and_then(|v| v.as_str()).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                        let b_year = b.data.get("year").and_then(|v| v.as_str()).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                        b_year.cmp(&a_year)
                    });

                    let works_json: Vec<Value> = works_list.iter().map(|p| {
                        let mut val = p.data.clone();
                        if let Some(map) = val.as_object_mut() {
                            if let Some(slug) = p.slug() {
                                map.insert("slug".to_string(), Value::String(slug.to_string()));
                            }
                            if let Some(url) = p.url() {
                                map.insert("url_path".to_string(), Value::String(url.to_string()));
                                map.insert("url".to_string(), Value::String(url.to_string()));
                            }
                        }
                        val
                    }).collect();
                    context.insert("works", &works_json);

                    if let Some(content) = post.content() {
                        context.insert("page_content", content);
                    }
                }
                "tweet" | "short" => {
                    target_layout = Some("post");
                    if let Some(content) = post.content() {
                        context.insert("page_content", content);
                    }
                }
                "friend" => {
                    if let Some(content) = post.content() {
                        context.insert("page_content", content);
                    }
                }
                _ => {}
            }
        }

        let template_name = target_layout
            .map(|layout| format!("{}.html", layout))
            .unwrap_or(binding);

        self.tera
            .render(&template_name, &context)
            .map_err(Error::Template)
    }

    /// 从文章列表中提取文档书籍（即 docs/ 下子目录且 layout 为 doc 的 README.md）
    fn get_doc_books(&self, posts: &[Post]) -> Vec<serde_json::Value> {
        let mut books: Vec<serde_json::Value> = Vec::new();
        for post in posts {
            let cats = post.categories();
            // 条件：在 docs 目录下，且是第二层级的 README.md (slug 为 index)，且 layout 为 doc
            if cats.first().map(|c| c == "docs").unwrap_or(false)
                && cats.len() == 2
                && post.slug() == Some("index")
                && post.data.get("layout").and_then(|v| v.as_str()) == Some("doc")
            {
                books.push(post.data.clone());
            }
        }
        books
    }

    /// 从文章列表中提取专栏（即 source/columns/ 下子目录且 layout 为 columns 的 README.md）
    pub fn get_columns(&self, posts: &[Post]) -> Vec<serde_json::Value> {
        let mut columns: Vec<serde_json::Value> = Vec::new();
        for post in posts {
            let cats = post.categories();
            if cats.first().map(|c| c == "columns" || c == "column").unwrap_or(false)
                && cats.len() == 2
                && post.slug() == Some("index")
                && post.data.get("layout").and_then(|v| v.as_str()) == Some("columns")
            {
                columns.push(post.data.clone());
            }
        }
        
        // 按创建时间倒序排序（最新的在前）
        columns.sort_by(|a, b| {
            let time_a = a.get("createTime").and_then(|v| v.as_str()).unwrap_or("");
            let time_b = b.get("createTime").and_then(|v| v.as_str()).unwrap_or("");
            time_b.cmp(time_a)
        });

        columns
    }

    /// 从文章列表中提取项目类型文章
    fn get_project_posts(&self, posts: &[Post]) -> Vec<serde_json::Value> {
        let mut projects: Vec<serde_json::Value> = Vec::new();
        for post in posts {
            if let Some(layout) = post.data.get("layout").and_then(|v| v.as_str()) {
                if layout == "project" {
                    let mut project = serde_json::Map::new();
                    if let Some(title) = post.data.get("title") {
                        project.insert("title".to_string(), title.clone());
                    }
                    if let Some(version) = post.data.get("version") {
                        project.insert("version".to_string(), version.clone());
                    }
                    if let Some(desc) = post.data.get("description") {
                        project.insert("description".to_string(), desc.clone());
                    }
                    if let Some(icon) = post.data.get("icon") {
                        let (is_img, icon_url) = Self::process_icon_value(icon);
                        project.insert("icon".to_string(), icon.clone());
                        project.insert("icon_url".to_string(), serde_json::Value::String(icon_url));
                        project.insert("is_img".to_string(), serde_json::Value::Bool(is_img));
                    }
                    if let Some(tags) = post.data.get("tags") {
                        project.insert("tags".to_string(), tags.clone());
                    }
                    if let Some(draft) = post.data.get("draft") {
                        project.insert("draft".to_string(), draft.clone());
                    }
                    if let Some(slug) = post.slug() {
                        // 构造与 generator 一致的输出路径
                        let categories = post.categories();
                        let path = if categories.is_empty() {
                            slug.to_string()
                        } else {
                            format!("{}/{}", categories.join("/"), slug)
                        };
                        project.insert("slug".to_string(), serde_json::Value::String(path));
                    }
                    if let Some(url) = post.url() {
                        project.insert("url".to_string(), serde_json::Value::String(url.to_string()));
                    }
                    projects.push(serde_json::Value::Object(project));
                }
            }
        }
        projects
    }

    /// 计算相关文章
    fn calculate_related_posts(&self, current_post: &Post, all_posts: &[Post]) -> Vec<Value> {
        let mut scored_posts: Vec<(f64, &Post)> = Vec::new();

        // 获取当前文章的标签和分类
        let current_tags = current_post.tags();
        let current_categories = current_post.categories();

        for post in all_posts {
            // 跳过当前文章本身
            if post.slug() == current_post.slug() {
                continue;
            }

            let mut score = 0.0;

            // 计算标签相似度（权重较高）
            let post_tags = post.tags();
            for tag in &current_tags {
                if post_tags.contains(tag) {
                    score += 2.0; // 每个匹配标签加2分
                }
            }

            // 计算分类相似度（权重中等）
            let post_categories = post.categories();
            for category in &current_categories {
                if post_categories.contains(category) {
                    score += 1.5; // 每个匹配分类加1.5分
                }
            }

            // 如果没有任何匹配，给予基础分（基于发布日期相近度）
            if score == 0.0 {
                // 简单的日期相近度计算（越近的文章分数越高）
                if let (Some(current_date), Some(post_date)) = (current_post.date(), post.date()) {
                    if let (Ok(current_dt), Ok(post_dt)) = (
                        NaiveDate::parse_from_str(current_date, "%Y-%m-%d"),
                        NaiveDate::parse_from_str(post_date, "%Y-%m-%d"),
                    ) {
                        let days_diff = current_dt.signed_duration_since(post_dt).num_days().abs();
                        score = 1.0 / (days_diff as f64 + 1.0); // 日期越近分数越高
                    }
                }
            }

            if score > 0.0 {
                scored_posts.push((score, post));
            }
        }

        // 按分数降序排序
        scored_posts.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        // 取前5个相关文章
        scored_posts
            .into_iter()
            .take(5)
            .map(|(_, post)| post.data.clone())
            .collect()
    }

    /// 渲染标签页面
    pub fn render_tags(&self, posts: &[Post], all_tags: &[Value]) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_tags", all_tags);

        self.tera
            .render("tags.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染单标签文章列表分页页面（倒分页：最大页为最新）
    pub fn render_tag_page(
        &self,
        posts: &[&Post],
        tag_name: &str,
        page: usize,
        posts_per_page: usize,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 总文章数与总页数
        let total_posts = posts.len();
        let total_pages = if total_posts == 0 {
            1
        } else {
            (total_posts + posts_per_page - 1) / posts_per_page
        };

        // 页码边界检查
        if total_pages > 0 && (page < 1 || page > total_pages) {
            return Err(Error::Other(format!(
                "无效的页码: {}，总页数: {}",
                page, total_pages
            )));
        }

        // 计算分页范围（倒分页，余数在最新一页）：
        let start_index = total_posts.saturating_sub(page * posts_per_page);
        let end_index = std::cmp::min(
            total_posts.saturating_sub((page - 1) * posts_per_page),
            total_posts,
        );
        let page_posts: Vec<Value> = posts[start_index..end_index].iter().map(|p| p.data.clone()).collect();

        // 页面 URL 构建函数：倒分页下，最后一页为 index.html，其余为 index{n}.html
        let tags_prefix = self.config.taxonomies_config().get_prefix("tags");
        let tags_base = if !tags_prefix.is_empty() {
            format!("{}/{}", tags_prefix, tag_name)
        } else {
            format!("/tags/{}", tag_name)
        };
        let page_url = |n: usize| -> String {
            if n == total_pages {
                format!("{}/index.html", tags_base)
            } else {
                format!("{}/index{}.html", tags_base, n)
            }
        };

        // 构建页码列表
        let mut pages_vec: Vec<Value> = Vec::new();
        for n in 1..=total_pages {
            let page_obj = serde_json::json!({
                "number": n,
                "url": page_url(n),
                "is_current": n == page
            });
            pages_vec.push(page_obj);
        }

        // 上一页/下一页链接：倒分页下，页码增为更新，页码减为更旧
        let previous = if page < total_pages {
            Some(page_url(page + 1))
        } else {
            None
        };
        let next = if page > 1 {
            Some(page_url(page - 1))
        } else {
            None
        };

        let paginator = serde_json::json!({
            "previous": previous,
            "next": next,
            "total_posts": total_posts,
            "start_index": start_index,
            "end_index": end_index,
            "pages": pages_vec
        });

        context.insert("posts", &page_posts);
        context.insert("tag_name", &tag_name);
        context.insert("paginator", &paginator);

        self.tera
            .render("tag.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染闲言（Tweets）分页列表页面（倒分页）
    pub fn render_tweets_page(
        &self,
        posts: &[&Post],
        page: usize,
        posts_per_page: usize,
    ) -> Result<String> {
        self.render_tweets_page_with_scope(posts, page, posts_per_page, None, None)
    }

    /// 渲染闲言（Tweets）分页列表页面，支持可选年份与月份归档过滤范围
    pub fn render_tweets_page_with_scope(
        &self,
        posts: &[&Post],
        page: usize,
        posts_per_page: usize,
        year: Option<&str>,
        month: Option<&str>,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        let total_posts = posts.len();
        let total_pages = if total_posts == 0 {
            1
        } else {
            (total_posts + posts_per_page - 1) / posts_per_page
        };

        if total_pages > 0 && (page < 1 || page > total_pages) {
            return Err(Error::Other(format!(
                "无效的页码: {}，总页数: {}",
                page, total_pages
            )));
        }

        // 计算分页范围（倒分页，余数在最新一页）：
        let start_index = total_posts.saturating_sub(page * posts_per_page);
        let end_index = std::cmp::min(
            total_posts.saturating_sub((page - 1) * posts_per_page),
            total_posts,
        );

        let page_posts: Vec<Value> = posts[start_index..end_index]
            .iter()
            .map(|p| p.data.clone())
            .collect();

        let tweets_prefix = self.config.taxonomies_config().get_prefix("tweets");
        let tweets_base = if !tweets_prefix.is_empty() {
            tweets_prefix.clone()
        } else {
            "/twitters".to_string()
        };

        let scope_base = match (year, month) {
            (Some(y), Some(m)) => format!("{}/{}/{}", tweets_base, y, m),
            (Some(y), None) => format!("{}/{}", tweets_base, y),
            _ => tweets_base.clone(),
        };

        let page_url = |n: usize| -> String {
            if n == total_pages {
                format!("{}/index.html", scope_base)
            } else {
                format!("{}/index{}.html", scope_base, n)
            }
        };

        let mut pages_vec: Vec<Value> = Vec::new();
        for n in 1..=total_pages {
            let page_obj = serde_json::json!({
                "number": n,
                "url": page_url(n),
                "is_current": n == page
            });
            pages_vec.push(page_obj);
        }

        let previous = if page < total_pages {
            Some(page_url(page + 1))
        } else {
            None
        };
        let next = if page > 1 {
            Some(page_url(page - 1))
        } else {
            None
        };

        let paginator = serde_json::json!({
            "previous": previous,
            "next": next,
            "total_posts": total_posts,
            "start_index": start_index,
            "end_index": end_index,
            "pages": pages_vec,
            "current_page": page,
            "total_pages": total_pages,
        });

        context.insert("posts", &page_posts);
        context.insert("current_page", &page);
        context.insert("total_pages", &total_pages);
        context.insert("has_previous_page", &(page < total_pages));
        context.insert("has_next_page", &(page > 1));
        context.insert("paginator", &paginator);
        context.insert("taxonomy_dir", &self.config.taxonomies_config().get_dir("tweets"));
        if let Some(y) = year {
            context.insert("tweet_year", y);
        }
        if let Some(m) = month {
            context.insert("tweet_month", m);
        }

        let page_title = match (year, month) {
            (Some(y), Some(m)) => format!("{}年{}月 · 闲言", y, m),
            (Some(y), None) => format!("{}年 · 闲言", y),
            _ => "闲言碎语".to_string(),
        };

        let page_data = serde_json::json!({
            "title": page_title,
            "layout": "tweets",
            "url": format!("{}/", scope_base),
        });
        context.insert("page", &page_data);

        // 如果存在 tweets.html 则使用 tweets.html，否则回退到 home.html 或 index.html
        if self.tera.get_template_names().any(|n| n == "tweets.html") {
            self.tera.render("tweets.html", &context).map_err(Error::Template)
        } else if self.tera.get_template_names().any(|n| n == "home.html") {
            self.tera.render("home.html", &context).map_err(Error::Template)
        } else {
            self.tera.render("index.html", &context).map_err(Error::Template)
        }
    }

    /// 渲染分类页面
    pub fn render_categories(
        &self,
        posts: &[Post],
        all_categories: &Value,
        all_tags: &[Value],
    ) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_categories", all_categories);

        // 获取热门标签（前10个）
        let tags: Vec<Value> = all_tags.iter().take(10).cloned().collect();
        context.insert("tags", &tags);

        // 获取最新文章（前5篇）
        let mut sorted_posts: Vec<&Post> = posts.iter().collect();
        sorted_posts.sort_by(|a, b| {
            let date_a = a.date().unwrap_or("");
            let date_b = b.date().unwrap_or("");
            date_b.cmp(date_a) // 降序排列，最新的在前
        });
        let recent_posts: Vec<Value> = sorted_posts
            .iter()
            .take(5)
            .map(|p| p.data.clone())
            .collect();
        context.insert("recent_posts", &recent_posts);

        self.tera
            .render("categories.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染归档页面
    pub fn render_archives(&self, posts: &[Post], all_years: &[Value]) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_years", all_years);

        self.tera
            .render("archives.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染年份归档页面（可选支持月份详情）
    pub fn render_year_archive(
        &self,
        posts: &[&Post],
        year: &str,
        month: Option<&str>,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("year", year);
        if let Some(m) = month {
            context.insert("month", m);
        }

        self.tera
            .render("year_archive.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染关于页面
    pub fn render_about(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 基础数据（用于侧边栏/站点信息）
        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);

        // 统计著作数（works/ 下 layout 为 work 的单页）
        let works_count = posts.iter()
            .filter(|p| {
                let c = p.categories();
                c.len() == 1 && (c[0] == "works" || c[0] == "work") && p.data.get("layout").and_then(|v| v.as_str()) == Some("work")
            })
            .count();
        context.insert("works_count", &works_count);

        // 统计专栏数（columns/ 下 layout 为 columns 的 README.md）
        let columns_list = self.get_columns(posts);
        context.insert("columns_count", &columns_list.len());

        // 读取并解析 about.md，注入页面内容与 frontmatter
        let possible_about_paths = [
            self.content_dir.join("about.md"),
            self.content_dir.join("source/about.md"),
            std::path::PathBuf::from("source/about.md"),
        ];

        let mut about_path = None;
        for path in &possible_about_paths {
            if path.exists() {
                about_path = Some(path.clone());
                break;
            }
        }

        if let Some(path) = about_path {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(Some(about_data)) = crate::post::PostParser::parse_file_content(
                    &content,
                    &path,
                    &self.content_dir,
                ) {
                    // 注入完整的 page 数据
                    context.insert("page", &about_data);
                    // 单独注入 page_content
                    if let Some(page_content) = about_data.get("content") {
                        context.insert("page_content", page_content);
                    }
                }
            }
        }

        self.tera
            .render("about.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染项目列表页面
    pub fn render_projects(&self, posts: &[Post]) -> Result<String> {
        let mut context = self.create_base_context();

        // 筛选 layout 为 project 的文章，提取关键信息
        let mut projects: Vec<serde_json::Value> = Vec::new();
        for post in posts {
            if let Some(layout) = post.data.get("layout").and_then(|v| v.as_str()) {
                if layout == "project" {
                    let mut project = serde_json::Map::new();
                    if let Some(title) = post.data.get("title") {
                        project.insert("title".to_string(), title.clone());
                    }
                    if let Some(version) = post.data.get("version") {
                        project.insert("version".to_string(), version.clone());
                    }
                    if let Some(desc) = post.data.get("description") {
                        project.insert("description".to_string(), desc.clone());
                    }
                    if let Some(icon) = post.data.get("icon") {
                        let (is_img, icon_url) = Self::process_icon_value(icon);
                        project.insert("icon".to_string(), icon.clone());
                        project.insert("icon_url".to_string(), serde_json::Value::String(icon_url));
                        project.insert("is_img".to_string(), serde_json::Value::Bool(is_img));
                    }
                    if let Some(tags) = post.data.get("tags") {
                        project.insert("tags".to_string(), tags.clone());
                    }
                    if let Some(slug) = post.slug() {
                        // 构造与 generator 一致的输出路径
                        let categories = post.categories();
                        let path = if categories.is_empty() {
                            slug.to_string()
                        } else {
                            format!("{}/{}", categories.join("/"), slug)
                        };
                        project.insert("slug".to_string(), serde_json::Value::String(path));
                    }
                    projects.push(serde_json::Value::Object(project));
                }
            }
        }

        context.insert("projects", &projects);

        self.tera
            .render("projects.html", &context)
            .map_err(Error::Template)
    }

    pub fn render_friends(&self, all_posts: &[Post]) -> Result<String> {
        let mut context = self.create_base_context();

        // 从所有 posts 中收集 layout: friend 的页面作为友链列表，按 weight 正序排列
        let mut friend_posts: Vec<Value> = all_posts.iter()
            .filter(|p| p.data.get("layout").and_then(|v| v.as_str()) == Some("friend"))
            .map(|p| p.data.clone())
            .collect();
        friend_posts.sort_by(|a, b| {
            let wa = a.get("weight").and_then(|v| v.as_i64()).unwrap_or(0);
            let wb = b.get("weight").and_then(|v| v.as_i64()).unwrap_or(0);
            wa.cmp(&wb)
        });
        context.insert("friends", &friend_posts);

        self.tera
            .render("friends.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染搜索页面
    pub fn render_search(&self, posts: &[Post], all_tags: &[Value]) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_tags", all_tags);

        self.tera
            .render("search.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染404页面
    pub fn render_404(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("all_tags", all_tags);
        context.insert("all_categories", all_categories);

        self.tera
            .render("404.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染分类页面
    pub fn render_category(&self, posts: &[&Post], category_name: &str) -> Result<String> {
        let mut context = self.create_base_context();

        // 转换 posts 为 JSON 值
        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("category_name", category_name);

        self.tera
            .render("category.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染单分类文章列表分页页面（倒分页：最大页为最新）
    pub fn render_category_page(
        &self,
        posts: &[&Post],
        category_path: &[String],
        page: usize,
        posts_per_page: usize,
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 总文章数与总页数
        let total_posts = posts.len();
        let total_pages = if total_posts == 0 {
            1
        } else {
            (total_posts + posts_per_page - 1) / posts_per_page
        };

        // 页码边界检查
        if total_pages > 0 && (page < 1 || page > total_pages) {
            return Err(Error::Other(format!(
                "无效的页码: {}，总页数: {}",
                page, total_pages
            )));
        }

        // 计算分页范围（倒分页，余数在最新一页）：
        let start_index = total_posts.saturating_sub(page * posts_per_page);
        let end_index = std::cmp::min(
            total_posts.saturating_sub((page - 1) * posts_per_page),
            total_posts,
        );
        let page_posts: Vec<Value> = posts[start_index..end_index].iter().map(|p| p.data.clone()).collect();

        // 分类名称（用于标题等展示）
        let category_name = category_path.last().cloned().unwrap_or_default();

        // 页面 URL 构建函数：倒分页下，最后一页为 index.html，其余为 index{n}.html
        let cat_prefix = self.config.taxonomies_config().get_prefix("categories");
        let base_path = if !cat_prefix.is_empty() {
            format!("{}/{}", cat_prefix, category_path.join("/"))
        } else {
            format!("/{}", category_path.join("/"))
        };
        let page_url = |n: usize| -> String {
            if n == total_pages {
                format!("{}/index.html", base_path)
            } else {
                format!("{}/index{}.html", base_path, n)
            }
        };

        // 构建页码列表
        let mut pages_vec: Vec<Value> = Vec::new();
        for n in 1..=total_pages {
            let page_obj = serde_json::json!({
                "number": n,
                "url": page_url(n),
                "is_current": n == page
            });
            pages_vec.push(page_obj);
        }

        // 上一页/下一页链接：倒分页下，页码增为更新，页码减为更旧
        let previous = if page < total_pages {
            Some(page_url(page + 1))
        } else {
            None
        };
        let next = if page > 1 {
            Some(page_url(page - 1))
        } else {
            None
        };

        let paginator = serde_json::json!({
            "previous": previous,
            "next": next,
            "total_posts": total_posts,
            "start_index": start_index,
            "end_index": end_index,
            "pages": pages_vec
        });

        // 构建面包屑导航
        let breadcrumbs: Vec<Value> = category_path
            .iter()
            .enumerate()
            .map(|(i, cat)| {
                let mut map = serde_json::Map::new();
                map.insert("name".to_string(), Value::String(cat.clone()));
                let link = if !cat_prefix.is_empty() {
                    format!("{}/{}/", cat_prefix, category_path[0..=i].join("/"))
                } else {
                    format!("/{}/", category_path[0..=i].join("/"))
                };
                map.insert("url".to_string(), Value::String(link));
                Value::Object(map)
            })
            .collect();
        context.insert("breadcrumbs", &breadcrumbs);

        context.insert("posts", &page_posts);
        context.insert("category_name", &category_name);
        context.insert("paginator", &paginator);

        self.tera
            .render("category.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染带侧边栏的分类页面
    pub fn render_category_with_sidebar(
        &self,
        posts: &[&Post],
        category_name: &str,
        category_path: &[String],
        subcategories: &[Value],
        related_tags: &[Value],
    ) -> Result<String> {
        let mut context = self.create_base_context();

        // 转换 posts 为 JSON 值
        let posts_json: Vec<Value> = posts.iter().map(|p| p.data.clone()).collect();
        context.insert("posts", &posts_json);
        context.insert("category_name", category_name);
        context.insert("category_path", category_path);
        context.insert("subcategories", subcategories);
        context.insert("related_tags", related_tags);

        // 构建面包屑导航
        let cat_prefix = self.config.taxonomies_config().get_prefix("categories");
        let breadcrumbs: Vec<Value> = category_path
            .iter()
            .enumerate()
            .map(|(i, cat)| {
                let mut map = serde_json::Map::new();
                map.insert("name".to_string(), Value::String(cat.clone()));
                let link = if !cat_prefix.is_empty() {
                    format!("{}/{}/", cat_prefix, category_path[0..=i].join("/"))
                } else {
                    format!("/{}/", category_path[0..=i].join("/"))
                };
                map.insert("url".to_string(), Value::String(link));
                Value::Object(map)
            })
            .collect();
        context.insert("breadcrumbs", &breadcrumbs);

        self.tera
            .render("category_with_sidebar.html", &context)
            .map_err(Error::Template)
    }

    /// 渲染专栏标签列表页
    pub fn render_columns_tag_page_html(&self, context: &tera::Context) -> Result<String> {
        self.tera
            .render("columns.html", context)
            .map_err(Error::Template)
    }

    /// 提取标题起始处的自然数字排序序列 (e.g. "1.10 xxx" -> [1, 10])
    fn natural_sort_key(s: &str) -> Vec<i64> {
        let mut parts = Vec::new();
        let mut current_num = String::new();
        for c in s.chars() {
            if c.is_ascii_digit() {
                current_num.push(c);
            } else if c == '.' {
                if !current_num.is_empty() {
                    parts.push(current_num.parse::<i64>().unwrap_or(0));
                    current_num.clear();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        if !current_num.is_empty() {
            parts.push(current_num.parse::<i64>().unwrap_or(0));
        }
        if parts.is_empty() {
            parts.push(i64::MAX);
        }
        parts
    }
}
