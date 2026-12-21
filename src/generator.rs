//! 静态文件生成器模块
//!
//! 负责生成静态网站文件

use crate::config::Config;
use crate::error::{Error, Result};
use crate::post::{Post, PostParser};
use crate::template::TemplateEngine;
use crate::utils::{copy_dir_recursive, strip_html_tags};
use chrono::TimeZone;

use serde_json::Value;
use std::path::Path;

/// 静态文件生成器
pub struct Generator {
    #[allow(dead_code)]
    config: Config,
    template_engine: TemplateEngine,
    pub mem_fs: Option<std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<u8>>>>>,
}

impl Generator {
    /// 创建新的生成器
    pub fn new<P: AsRef<std::path::Path>>(config: Config, md_dir: P) -> Result<Self> {
        let template_engine = TemplateEngine::new(config.clone(), md_dir)?;

        Ok(Generator {
            config,
            template_engine,
            mem_fs: None,
        })
    }

    /// 注入虚拟内存文件系统以供 Serve 阶段进行内存无落盘编译
    pub fn with_mem_fs(mut self, mem_fs: std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<u8>>>>) -> Self {
        self.mem_fs = Some(mem_fs);
        self
    }

    /// 是否应该包含草稿（在开发环境、测试域名如 dev.yishulun.com、localhost、127.0.0.1 等时包含）
    pub fn should_include_drafts(&self) -> bool {
        self.config.is_dev_or_test_domain()
    }

    /// 按 URL 按需渲染单个页面（开发模式用）
    pub fn render_post_by_url(&self, url: &str, all_posts: &[Post]) -> Result<String> {
        let post = all_posts.iter()
            .find(|p| p.data.get("url").and_then(|v| v.as_str()) == Some(url))
            .ok_or_else(|| Error::Other(format!("未找到匹配URL的文章: {}", url)))?;
        self.template_engine.render_post(post, all_posts)
    }

    fn write_file<P: AsRef<Path>>(&self, path: P, content: &str) -> Result<()> {
        self.write_file_bytes(path, content.as_bytes())
    }

    fn write_file_bytes<P: AsRef<Path>>(&self, path: P, content: &[u8]) -> Result<()> {
        if let Some(mem_fs) = &self.mem_fs {
            let path = path.as_ref();
            let path_str = path.to_string_lossy().replace("\\", "/");
            let key = if let Some(idx) = path_str.find("/public/") {
                path_str[idx + 7..].to_string()
            } else if let Some(idx) = path_str.find("public/") {
                format!("/{}", &path_str[idx + 7..])
            } else {
                format!("/{}", path.file_name().unwrap_or_default().to_string_lossy())
            };

            println!("[DEBUG] 写入虚拟内存文件: {} (key: {})", path.display(), key);
            let mut map = mem_fs.write().unwrap();
            map.insert(key, content.to_vec());
            Ok(())
        } else {
            std::fs::write(path.as_ref(), content)?;
            Ok(())
        }
    }

    /// 构建网站
    pub fn build<P: AsRef<Path>, Q: AsRef<Path>>(&self, md_dir: P, output_dir: Q) -> Result<()> {
        let md_dir = md_dir.as_ref();
        let output_dir = output_dir.as_ref();

        println!("正在构建网站...");

        // 清理并重新创建输出目录
        if output_dir.exists() {
            let mut retries = 5;
            loop {
                match std::fs::remove_dir_all(output_dir) {
                    Ok(_) => break,
                    Err(e) => {
                        retries -= 1;
                        if retries == 0 {
                            return Err(Error::Other(format!("无法清理输出目录 {:?}: {}", output_dir, e)));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        }
        std::fs::create_dir_all(output_dir)?;

        // 写出打包在二进制中的主题静态资源到输出目录（若存在本地静态目录，随后拷贝以覆盖）
        crate::utils::write_embedded_theme_static(output_dir)?;
        // 若本地存在主题静态目录，拷贝以覆盖（保留用户覆盖能力）
        let runtime_paths = crate::utils::RuntimePathsBuilder::new()
            .md_dir(md_dir)
            .theme_name(self.config.theme_name())
            .build();
        let theme_static_dir = runtime_paths.theme_static_dir;
        if theme_static_dir.exists() {
            copy_dir_recursive(&theme_static_dir, output_dir)?;
        }

        // 递归复制源目录下的所有非 Markdown 且非隐藏文件，保持相对路径（并在配置了分类法别名时同步复制到别名目录）
        crate::utils::copy_non_md_recursive_preserve_paths(md_dir, output_dir, Some(&self.config.taxonomies_config()))?;

        // 列出所有文章（根据环境决定是否包含草稿）
        let posts = PostParser::list_posts_with_config(md_dir, self.should_include_drafts(), Some(&self.config))?;

        // 首次构建时生成侧边栏数据（可手动编辑，写入优先项目根）
        crate::utils::ensure_sidebar_data(md_dir, &posts)?;

        // 统计标签、年份和分类
        let all_tags = PostParser::collect_tags(&posts);
        let all_years = PostParser::collect_years(&posts);
        let all_categories = PostParser::generate_hierarchical_categories(&posts);

        // 获取分类法路径配置
        let taxonomies = self.config.taxonomies_config();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 渲染首页（Home 布局，集成 home.md 内容与导航）
        let index_html = if total_pages > 1 {
            // 有分页时，首页显示最后一页（最新页）
            self.template_engine.render_home_page(
                &posts,
                &all_tags,
                &all_categories,
                total_pages,
            )?
        } else {
            // 仅1页时，显示 Home 第1页（注：render_home内部不处理分页，对应第0页）
            self.template_engine
                .render_home(&posts, &all_tags, &all_categories)?
        };
        self.write_file(output_dir.join("index.html"), &index_html)
            .map_err(|e| Error::Other(format!("无法写入首页文件: {}", e)))?;

        // 生成首页分页页面（根目录 index{n}.html，第0页为 index.html）
        self.generate_index_pages(&posts, &all_tags, &all_categories, output_dir)?;

        // 渲染每篇文章
        for post in &posts {
            // 如果是站点首页对应的 README.md (categories为空且slug为index)，则跳过，因为首页由 render_home_page 单独渲染并写入 index.html
            if post.categories().is_empty() && post.slug() == Some("index") {
                continue;
            }
            let post_html = self.template_engine.render_post(post, &posts)?;
            if let Some(url) = post.url() {
                let rel_path = url.trim_start_matches('/');
                let out_path = output_dir.join(rel_path);

                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        Error::Other(format!("无法创建文章输出目录 {:?}: {}", parent, e))
                    })?;
                }

                self.write_file(&out_path, &post_html)
                    .map_err(|e| Error::Other(format!("无法写入文章文件 {:?}: {}", out_path, e)))?;
            }
        }

        // 渲染标签页（双路写入以兼容 /tags.html 与 /tags/）
        let tags_html = self.template_engine.render_tags(&posts, &all_tags)?;
        let tags_dir_name = taxonomies.get_dir("tags");
        let tags_dir = output_dir.join(&tags_dir_name);
        std::fs::create_dir_all(&tags_dir)?;
        self.write_file(tags_dir.join("index.html"), &tags_html)
            .map_err(|e| Error::Other(format!("无法写入 {}/index.html 标签页: {}", tags_dir_name, e)))?;
        self.write_file(output_dir.join(format!("{}.html", tags_dir_name)), &tags_html)
            .map_err(|e| Error::Other(format!("无法写入 {}.html 标签页: {}", tags_dir_name, e)))?;

        // 生成单标签文章列表分页页面
        self.generate_tag_pages(&posts, output_dir)?;

        // 生成专栏标签分类页面
        self.generate_columns_tag_pages(&posts, output_dir.as_ref())?;

        // 渲染分类页
        let categories_html =
            self.template_engine
                .render_categories(&posts, &all_categories, &all_tags)?;
        let cat_dir_name = taxonomies.get_dir("categories");
        let categories_dir = output_dir.join(&cat_dir_name);
        std::fs::create_dir_all(&categories_dir)?;
        self.write_file(categories_dir.join("index.html"), &categories_html)
            .map_err(|e| Error::Other(format!("无法写入分类页: {}", e)))?;
        self.write_file(output_dir.join(format!("{}.html", cat_dir_name)), &categories_html)
            .map_err(|e| Error::Other(format!("无法写入分类页: {}", e)))?;

        // 为每个分类生成分类索引页面
        self.generate_category_pages(&posts, output_dir)?;

        // 为闲言（tweets）生成分页索引页面
        self.generate_tweets_pages(&posts, output_dir)?;

        // 渲染归档页
        let archives_html = self.template_engine.render_archives(&posts, &all_years)?;
        let archives_dir_name = taxonomies.get_dir("archives");
        let archives_dir = output_dir.join(&archives_dir_name);
        std::fs::create_dir_all(&archives_dir)?;
        self.write_file(archives_dir.join("index.html"), &archives_html)
            .map_err(|e| Error::Other(format!("无法写入归档页: {}", e)))?;
        self.write_file(output_dir.join(format!("{}.html", archives_dir_name)), &archives_html)
            .map_err(|e| Error::Other(format!("无法写入归档页: {}", e)))?;

        // 生成年份归档页
        self.generate_year_archive_pages(&posts, output_dir)?;

        // 渲染关于页面
        let about_html = self
            .template_engine
            .render_about(&posts, &all_tags, &all_categories)?;
        let about_rel = taxonomies.about.trim_start_matches('/');
        let about_path = output_dir.join(about_rel);
        if let Some(parent) = about_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.write_file(&about_path, &about_html)
            .map_err(|e| Error::Other(format!("无法写入关于页面: {}", e)))?;

        // 渲染友链页面
        let friends_html = self.template_engine.render_friends(&posts)?;
        let friends_dir_name = taxonomies.get_dir("friends");
        let friends_dir = output_dir.join(&friends_dir_name);
        std::fs::create_dir_all(&friends_dir)?;
        self.write_file(friends_dir.join("index.html"), &friends_html)
            .map_err(|e| Error::Other(format!("无法写入友链页面: {}", e)))?;
        self.write_file(output_dir.join(format!("{}.html", friends_dir_name)), &friends_html)
            .map_err(|e| Error::Other(format!("无法写入友链页面: {}", e)))?;

        // 渲染搜索页面
        let search_html = self.template_engine.render_search(&posts, &all_tags)?;
        self.write_file(output_dir.join("search.html"), &search_html)
            .map_err(|e| Error::Other(format!("无法写入搜索页面: {}", e)))?;

        // 渲染404页面（同时写入 404.html 与 404/index.html）
        let not_found_html = self
            .template_engine
            .render_404(&posts, &all_tags, &all_categories)?;
        self.write_file(output_dir.join("404.html"), &not_found_html)
            .map_err(|e| Error::Other(format!("无法写入404页面: {}", e)))?;
        let not_found_dir = output_dir.join("404");
        std::fs::create_dir_all(&not_found_dir)?;
        self.write_file(not_found_dir.join("index.html"), &not_found_html)
            .map_err(|e| Error::Other(format!("无法写入404目录页面: {}", e)))?;

        // 生成搜索索引
        self.generate_search_index(&posts, output_dir)?;

        // 生成 RSS（按开关）
        let rss_enabled = self
            .config
            .data
            .get("features")
            .and_then(|v| v.get("rss"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if rss_enabled {
            self.generate_rss(&posts, output_dir)?;
        }

        // 生成 Sitemap（按开关）
        let sitemap_enabled = self
            .config
            .data
            .get("features")
            .and_then(|v| v.get("sitemap"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if sitemap_enabled {
            self.generate_sitemap(&posts, output_dir)?;
        }

        println!("网站构建成功！静态文件已生成到 {:?} 目录。", output_dir);

        // 生成 robots.txt
        let domain = self
            .config
            .site()
            .get("domain")
            .and_then(|v| v.as_str())
            .map(|s| s.trim_end_matches('/'))
            .unwrap_or("")
            .to_string();

        if !domain.is_empty() {
            let robots_txt = format!("User-agent: *\nAllow: /\n\nSitemap: {}/sitemap.xml", domain);
            self.write_file(output_dir.join("robots.txt"), &robots_txt)
                .map_err(|e| Error::Other(format!("无法写入 robots.txt: {}", e)))?;
            println!("robots.txt 已生成");
        } else {
            println!("警告: 未配置 site.domain，跳过生成 robots.txt");
        }

        Ok(())
    }

    // 已移除：get_subcategories（未使用）

    /// 生成单标签分页页面（URL: tags/{tag}/index.html, index2.html, index3.html ...）
    fn generate_tag_pages<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 每页数量从 config.tags.posts_per_page 读取，回退到 homepage.posts_per_page，再回退到默认 8
        let posts_per_page = self
            .config
            .data
            .get("tags")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(8) as usize;

        // 收集所有唯一标签名
        let mut tag_set: std::collections::HashSet<String> = std::collections::HashSet::new();
        for post in posts {
            for tag in post.tags() {
                tag_set.insert(tag.clone());
            }
        }

        // 为每个标签生成分页页面
        for tag_name in tag_set.into_iter() {
            // 筛选并按日期降序排序该标签下的文章
            let mut tag_posts: Vec<&Post> = posts
                .iter()
                .filter(|p| p.tags().contains(&tag_name))
                .collect();
            tag_posts.sort_by(|a, b| {
                let date_a = a.date().unwrap_or("");
                let date_b = b.date().unwrap_or("");
                date_b.cmp(date_a)
            });

            let total_posts = tag_posts.len();
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page - 1) / posts_per_page
            };

            // 创建输出目录：public/{tags_dir}/{tag_name}/
            let tags_dir_name = self.config.taxonomies_config().get_dir("tags");
            let tag_dir = output_dir.join(&tags_dir_name).join(&tag_name);
            std::fs::create_dir_all(&tag_dir)
                .map_err(|e| Error::Other(format!("无法创建标签目录 {:?}: {}", tag_dir, e)))?;

            // 逐页渲染并输出：倒分页（最大页为最新，生成为 index.html）
            for page in 1..=total_pages {
                let html = self.template_engine.render_tag_page(
                    &tag_posts,
                    &tag_name,
                    page,
                    posts_per_page,
                )?;
                if page == total_pages {
                    let out_path = tag_dir.join("index.html");
                    self.write_file(&out_path, &html).map_err(|e| {
                        Error::Other(format!("无法写入标签分页文件 {:?}: {}", out_path, e))
                    })?;
                    if total_pages > 1 {
                        let out_path_n = tag_dir.join(format!("index{}.html", total_pages));
                        self.write_file(&out_path_n, &html).map_err(|e| {
                            Error::Other(format!("无法写入标签分页文件 {:?}: {}", out_path_n, e))
                        })?;
                    }
                } else {
                    let out_path = tag_dir.join(format!("index{}.html", page));
                    self.write_file(&out_path, &html).map_err(|e| {
                        Error::Other(format!("无法写入标签分页文件 {:?}: {}", out_path, e))
                    })?;
                }
            }
        }

        println!("已生成标签分页页面：路径模式 tags/<name>/index[.N].html");
        Ok(())
    }

    /// 生成专栏标签分类页面
    fn generate_columns_tag_pages(&self, posts: &[Post], output_dir: &Path) -> Result<()> {
        let output_path = output_dir;
        
        // 1. 寻找专栏主页的 post 模板（通常是 categories = ["columns"] 或 ["column"], slug = "index"）
        let columns_homepage_post = posts.iter().find(|p| {
            let cats = p.categories();
            cats.first().map(|c| c == "columns" || c == "column").unwrap_or(false)
                && cats.len() == 1
                && p.slug() == Some("index")
                && p.data.get("layout").and_then(|v| v.as_str()) == Some("columns")
        });

        let base_post = match columns_homepage_post {
            Some(p) => p,
            None => return Ok(()),
        };

        // 2. 提取所有的专栏列表
        let all_columns = self.template_engine.get_columns(posts);
        let columns_count = all_columns.len();

        // 3. 提取所有唯一的标签
        let mut unique_tags = std::collections::HashSet::new();
        for col in &all_columns {
            if let Some(tags) = col.get("tags").and_then(|v| v.as_array()) {
                for tag in tags {
                    if let Some(tag_str) = tag.as_str() {
                        unique_tags.insert(tag_str.to_string());
                    }
                }
            }
        }

        // 4. 创建专栏标签存储目录：public/{columns_dir}/tags/
        let col_dir_name = self.config.taxonomies_config().get_dir("columns");
        let col_tags_dir = output_path.join(&col_dir_name).join("tags");
        std::fs::create_dir_all(&col_tags_dir)
            .map_err(|e| Error::Other(format!("无法创建专栏标签目录 {:?}: {}", col_tags_dir, e)))?;

        // 5. 生成各个标签页面
        for tag in &unique_tags {
            // 过滤匹配当前标签的专栏
            let filtered_columns: Vec<serde_json::Value> = all_columns
                .iter()
                .filter(|col| {
                    if let Some(tags) = col.get("tags").and_then(|v| v.as_array()) {
                        tags.iter().any(|t| t.as_str() == Some(tag.as_str()))
                    } else {
                        false
                    }
                })
                .cloned()
                .collect();

            let mut context = self.template_engine.create_base_context();
            context.insert("columns", &filtered_columns);
            context.insert("active_tag", &tag);
            context.insert("columns_count", &columns_count);

            // 收集并排序所有唯一标签
            let mut sorted_all_tags: Vec<String> = unique_tags.iter().cloned().collect();
            sorted_all_tags.sort();
            context.insert("unique_tags", &sorted_all_tags);

            // 克隆专栏首页数据作为 page 并修改 title
            let mut page_data = base_post.data.clone();
            if let Some(obj) = page_data.as_object_mut() {
                obj.insert("title".to_string(), serde_json::Value::String(format!("{} - 专栏", tag)));
            }
            context.insert("page", &page_data);

            if let Some(content) = base_post.content() {
                context.insert("page_content", content);
            }

            // 渲染
            let html = self.template_engine.render_columns_tag_page_html(&context)?;
            let file_name = format!("{}.html", tag);
            let out_path = col_tags_dir.join(file_name);
            self.write_file(&out_path, &html)
                .map_err(|e| Error::Other(format!("无法写入专栏标签文件 {:?}: {}", out_path, e)))?;
        }

        Ok(())
    }

    /// 仅为指定标签集合生成分页页面（倒分页），并输出详细路径日志
    fn generate_tag_pages_for<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        tags: &std::collections::HashSet<String>,
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        let posts_per_page = self
            .config
            .data
            .get("tags")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(8) as usize;

        let tags_dir_name = self.config.taxonomies_config().get_dir("tags");
        for tag_name in tags.iter() {
            let mut rebuilt_paths: Vec<String> = Vec::new();
            let mut tag_posts: Vec<&Post> = posts
                .iter()
                .filter(|p| p.tags().contains(tag_name))
                .collect();
            tag_posts.sort_by(|a, b| {
                let da = a.date().unwrap_or("");
                let db = b.date().unwrap_or("");
                db.cmp(da)
            });

            let total_posts = tag_posts.len();
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page - 1) / posts_per_page
            };

            let tag_dir = output_dir.join(&tags_dir_name).join(tag_name);
            std::fs::create_dir_all(&tag_dir)
                .map_err(|e| Error::Other(format!("无法创建标签目录 {:?}: {}", tag_dir, e)))?;

            for page in 1..=total_pages {
                let html = self.template_engine.render_tag_page(
                    &tag_posts,
                    tag_name,
                    page,
                    posts_per_page,
                )?;
                let file_name = if page == total_pages {
                    "index.html".to_string()
                } else {
                    format!("index{}.html", page)
                };
                let out_path = tag_dir.join(file_name);
                self.write_file(&out_path, &html).map_err(|e| {
                    Error::Other(format!("无法写入标签分页文件 {:?}: {}", out_path, e))
                })?;
                let rel = out_path.strip_prefix(output_dir).unwrap_or(&out_path);
                rebuilt_paths.push(format!("/{}", rel.to_string_lossy()));
            }
            println!(
                "标签重建: '{}' 共 {} 页 -> {}",
                tag_name,
                total_pages,
                rebuilt_paths.join(", ")
            );
        }
        Ok(())
    }

    // 已移除：get_related_tags（未使用）

    /// 为每个分类生成分页页面（倒分页）：最大页（最新）为 index.html，其余为 indexN.html
    fn generate_category_pages<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 每页数量从 config.categories.posts_per_page 读取，回退到 homepage.posts_per_page，再回退到默认 8
        let posts_per_page = self
            .config
            .data
            .get("categories")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(8) as usize;

        // 收集所有分类路径（包括多层级分类，排除专栏、推文、友链、项目、著作等独立 taxonomy）
        let mut category_paths: std::collections::HashSet<Vec<String>> =
            std::collections::HashSet::new();
        for post in posts {
            let cats = post.categories();
            if !cats.is_empty() {
                let top_cat = &cats[0];
                if matches!(
                    top_cat.as_str(),
                    "columns"
                        | "column"
                        | "projects"
                        | "project"
                        | "works"
                        | "work"
                        | "friends"
                        | "friend"
                        | "tweets"
                        | "tweet"
                        | "short"
                ) {
                    continue;
                }
                // 为每个分类路径的每个层级生成索引页面
                for i in 1..=cats.len() {
                    let path = cats[0..i].to_vec();
                    category_paths.insert(path);
                }
            }
        }

        let cat_prefix = self.config.taxonomies_config().get_prefix("categories");
        let cat_dir_name = self.config.taxonomies_config().get_dir("categories");

        // 为每个分类路径生成分页页面（倒分页）
        for category_path in category_paths.into_iter() {
            // 获取该分类路径下的所有文章，并按日期降序排序（最新在前）
            let mut category_posts: Vec<&Post> = posts
                .iter()
                .filter(|post| {
                    let post_cats = post.categories();
                    post_cats.len() >= category_path.len()
                        && post_cats[0..category_path.len()] == category_path
                })
                .collect();
            category_posts.sort_by(|a, b| {
                let date_a = a.date().unwrap_or("");
                let date_b = b.date().unwrap_or("");
                date_b.cmp(date_a)
            });

            // 构建分类目录路径
            let category_dir = if !cat_prefix.is_empty() {
                output_dir.join(&cat_dir_name).join(category_path.join("/"))
            } else {
                output_dir.join(category_path.join("/"))
            };
            std::fs::create_dir_all(&category_dir)
                .map_err(|e| Error::Other(format!("无法创建分类目录 {:?}: {}", category_dir, e)))?;

            // 计算总页数
            let total_posts = category_posts.len();
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page - 1) / posts_per_page
            };

            // 检查是否已经存在手动定义的 index 文章（如 README.md 映射而来）
            let has_manual_index = category_posts.iter().any(|p| {
                p.categories() == category_path && p.slug() == Some("index")
            });

            // 逐页渲染并输出：倒分页（最大页为最新，生成为 index.html）
            for page in 1..=total_pages {
                let html = self.template_engine.render_category_page(
                    &category_posts,
                    &category_path,
                    page,
                    posts_per_page,
                )?;
                if page == total_pages {
                    if !has_manual_index {
                        let out_path = category_dir.join("index.html");
                        self.write_file(&out_path, &html).map_err(|e| {
                            Error::Other(format!("无法写入分类分页文件 {:?}: {}", out_path, e))
                        })?;
                    }
                    if total_pages > 1 {
                        let out_path_n = category_dir.join(format!("index{}.html", total_pages));
                        self.write_file(&out_path_n, &html).map_err(|e| {
                            Error::Other(format!("无法写入分类分页文件 {:?}: {}", out_path_n, e))
                        })?;
                    }
                } else {
                    let out_path = category_dir.join(format!("index{}.html", page));
                    self.write_file(&out_path, &html).map_err(|e| {
                        Error::Other(format!("无法写入分类分页文件 {:?}: {}", out_path, e))
                    })?;
                }
            }
        }

        println!("已生成分类分页页面：路径模式 <category-path>/index[.N].html");
        Ok(())
    }

    /// 仅为指定分类路径集合生成分页页面（倒分页），并输出详细路径日志
    fn generate_category_pages_for<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        category_paths: &std::collections::HashSet<Vec<String>>,
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        let posts_per_page = self
            .config
            .data
            .get("categories")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(8) as usize;

        let cat_prefix = self.config.taxonomies_config().get_prefix("categories");
        let cat_dir_name = self.config.taxonomies_config().get_dir("categories");

        for category_path in category_paths.iter() {
            if category_path.is_empty() {
                continue;
            }
            let top_cat = &category_path[0];
            if matches!(
                top_cat.as_str(),
                "columns"
                    | "column"
                    | "projects"
                    | "project"
                    | "works"
                    | "work"
                    | "friends"
                    | "friend"
                    | "tweets"
                    | "tweet"
                    | "short"
            ) {
                continue;
            }
            let mut rebuilt_paths: Vec<String> = Vec::new();
            let mut category_posts: Vec<&Post> = posts
                .iter()
                .filter(|post| {
                    let pc = post.categories();
                    pc.len() >= category_path.len() && pc[0..category_path.len()] == *category_path
                })
                .collect();
            category_posts.sort_by(|a, b| {
                let da = a.date().unwrap_or("");
                let db = b.date().unwrap_or("");
                db.cmp(da)
            });

            let category_dir = if !cat_prefix.is_empty() {
                output_dir.join(&cat_dir_name).join(category_path.join("/"))
            } else {
                output_dir.join(category_path.join("/"))
            };
            std::fs::create_dir_all(&category_dir)
                .map_err(|e| Error::Other(format!("无法创建分类目录 {:?}: {}", category_dir, e)))?;

            let total_posts = category_posts.len();
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page - 1) / posts_per_page
            };

            // 检查是否已经存在手动定义的 index 文章
            let has_manual_index = category_posts.iter().any(|p| {
                p.categories() == *category_path && p.slug() == Some("index")
            });

            for page in 1..=total_pages {
                let html = self.template_engine.render_category_page(
                    &category_posts,
                    category_path,
                    page,
                    posts_per_page,
                )?;
                let file_name = if page == total_pages {
                    if has_manual_index {
                        continue;
                    }
                    "index.html".to_string()
                } else {
                    format!("index{}.html", page)
                };
                let out_path = category_dir.join(file_name);
                self.write_file(&out_path, &html).map_err(|e| {
                    Error::Other(format!("无法写入分类分页文件 {:?}: {}", out_path, e))
                })?;
                let rel = out_path.strip_prefix(output_dir).unwrap_or(&out_path);
                rebuilt_paths.push(format!("/{}", rel.to_string_lossy()));
            }
            println!(
                "分类重建: '{}' 共 {} 页 -> {}",
                category_path.join("/"),
                total_pages,
                rebuilt_paths.join(", ")
            );
        }
        Ok(())
    }

    /// 生成首页分页页面
    fn generate_index_pages<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 获取每页文章数量配置
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        // 计算总页数
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 如果只有1页，不需要生成分页页面
        if total_pages <= 1 {
            return Ok(());
        }

        // 生成所有分页页面为根目录文件 index{n}.html
        // 从第 1 页到 total_pages 页
        for page in 1..=total_pages {
            let page_html = self
                .template_engine
                .render_home_page(posts, all_tags, all_categories, page)
                .map_err(|e| Error::Other(format!("无法渲染第{}页: {}", page, e)))?;

            // 根目录下命名为 index{n}.html
            let page_file = output_dir.join(format!("index{}.html", page));

            self.write_file(&page_file, &page_html)
                .map_err(|e| Error::Other(format!("无法写入分页文件 {:?}: {}", page_file, e)))?;
        }

        println!(
            "已生成首页分页页面：共{}页，路径 index{{n}}.html（首页为 index.html）",
            total_pages
        );

        Ok(())
    }

    /// 仅为指定页码集合生成首页分页页面，并输出详细路径日志
    fn generate_index_pages_for<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        all_tags: &[Value],
        all_categories: &Value,
        pages: &std::collections::HashSet<usize>,
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 每页数量
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;

        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;
        if total_pages == 0 || pages.is_empty() {
            return Ok(());
        }

        let mut list: Vec<usize> = pages
            .iter()
            .cloned()
            .filter(|p| *p <= total_pages)
            .collect();
        list.sort_unstable();

        let mut rebuilt_paths: Vec<String> = Vec::new();
        for page in list {
            if page == total_pages {
                let html = if total_pages > 1 {
                    self.template_engine.render_home_page(posts, all_tags, all_categories, total_pages)?
                } else {
                    self.template_engine.render_home(posts, all_tags, all_categories)?
                };
                let out_path = output_dir.join("index.html");
                self.write_file(&out_path, &html)
                    .map_err(|e| Error::Other(format!("无法写入首页文件 {:?}: {}", out_path, e)))?;
                rebuilt_paths.push("/index.html".to_string());

                if total_pages > 1 {
                    let out_path_n = output_dir.join(format!("index{}.html", total_pages));
                    self.write_file(&out_path_n, &html)
                        .map_err(|e| Error::Other(format!("无法写入分页文件 {:?}: {}", out_path_n, e)))?;
                    rebuilt_paths.push(format!("/index{}.html", total_pages));
                }
            } else {
                let html = self
                    .template_engine
                    .render_home_page(posts, all_tags, all_categories, page)
                    .map_err(|e| Error::Other(format!("无法渲染第{}页: {}", page, e)))?;
                let out_path = output_dir.join(format!("index{}.html", page));
                self.write_file(&out_path, &html)
                    .map_err(|e| Error::Other(format!("无法写入分页文件 {:?}: {}", out_path, e)))?;
                let rel = out_path.strip_prefix(output_dir).unwrap_or(&out_path);
                rebuilt_paths.push(format!("/{}", rel.to_string_lossy()));
            }
        }
        println!(
            "首页分页重建 {} 个 -> {}",
            rebuilt_paths.len(),
            rebuilt_paths.join(", ")
        );
        Ok(())
    }

    /// 生成搜索索引
    fn generate_search_index<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();
        let mut search_data = Vec::new();

        for (i, post) in posts.iter().enumerate() {
            // 提取文章内容，移除HTML标签
            let content = post.content().unwrap_or("");
            let content_with_spaces = content
                .replace("<", " <") // 在标签前添加空格
                .replace(">", "> "); // 在标签后添加空格

            let content_text = strip_html_tags(&content_with_spaces);

            let slug = post.slug().unwrap_or("");
            let url = post.url().unwrap_or("");

            let search_item = serde_json::json!({
                "id": i,
                "title": post.title().unwrap_or(""),
                "content": content_text,
                "tags": post.tags(),
                "categories": post.categories(),
                "slug": slug,
                "date": post.date().unwrap_or(""),
                "url": url
            });
            search_data.push(search_item);
        }

        let search_json = serde_json::to_string_pretty(&search_data)
            .map_err(|e| Error::Other(format!("无法序列化搜索数据: {}", e)))?;

        self.write_file(output_dir.join("search.json"), &search_json)
            .map_err(|e| Error::Other(format!("无法写入搜索索引文件: {}", e)))?;

        println!("搜索索引已生成：{:?}/search.json", output_dir);

        Ok(())
    }

    /// 生成 RSS (RSS 2.0 简版)
    fn generate_rss<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 站点信息
        let site = self.config.data.get("site");
        let site_name = site
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("RustPress Blog");
        let site_desc = site
            .and_then(|v| v.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or("A RustPress site");
        // 优先使用自定义域名字段，其次回退 base_url
        let base_url = site
            .and_then(|v| v.get("domain"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                site.and_then(|v| v.get("base_url"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        let base = base_url.trim_end_matches('/');

        // 简单 XML 转义函数
        fn escape_xml(s: &str) -> String {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;")
        }

        let mut items_xml = String::new();
        for post in posts {
            let title = escape_xml(post.title().unwrap_or(""));
            let path = post.url().unwrap_or("");
            let link = format!("{}{}", base, path);

            let content = post.content().unwrap_or("");
            let content_with_spaces = content.replace('<', " <").replace('>', "> ");
            let text = strip_html_tags(&content_with_spaces);
            let summary: String = text.chars().take(400).collect();
            let description = escape_xml(summary.trim());

            let pub_date = post.date().unwrap_or("");
            let guid = &link;

            items_xml.push_str(&format!(
                "  <item>\n    <title>{}</title>\n    <link>{}</link>\n    <guid isPermaLink=\"true\">{}</guid>\n    <description>{}</description>\n    <pubDate>{}</pubDate>\n  </item>\n",
                title, link, guid, description, pub_date
            ));
        }

        let rss_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\">\n<channel>\n  <title>{}</title>\n  <link>{}</link>\n  <description>{}</description>\n{}\n</channel>\n</rss>\n",
            escape_xml(site_name),
            escape_xml(base_url),
            escape_xml(site_desc),
            items_xml
        );

        self.write_file(output_dir.join("rss.xml"), &rss_xml)
            .map_err(|e| Error::Other(format!("无法写入RSS文件: {}", e)))?;
        println!("RSS 已生成：{:?}/rss.xml", output_dir);
        Ok(())
    }

    /// 生成 Sitemap (包含首页分页、文章、标签分页、分类分页、年份归档与主要静态页)
    fn generate_sitemap<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 基础 URL
        let base_url = self
            .config
            .data
            .get("site")
            .and_then(|v| v.get("domain"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                self.config
                    .data
                    .get("site")
                    .and_then(|v| v.get("base_url"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        let base = base_url.trim_end_matches('/');

        let mut urls: Vec<String> = Vec::new();

        // 首页与分页
        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;
        urls.push(format!("{}/index.html", base));
        for page in 1..=std::cmp::max(1, total_pages.saturating_sub(1)) {
            urls.push(format!("{}/index{}.html", base, page));
        }

        // 文章页
        for post in posts {
            let path = post.url().unwrap_or("");
            urls.push(format!("{}{}", base, path));
        }

        // 标签分页（倒分页）
        let taxonomies = self.config.taxonomies_config();
        let mut tag_set: std::collections::HashSet<String> = std::collections::HashSet::new();
        for p in posts {
            for t in p.tags() {
                tag_set.insert(t.clone());
            }
        }
        let tags_dir_name = taxonomies.get_dir("tags");
        for tag in tag_set.into_iter() {
            let mut tag_posts: Vec<&Post> =
                posts.iter().filter(|p| p.tags().contains(&tag)).collect();
            tag_posts.sort_by(|a, b| {
                let da = a.date().unwrap_or("");
                let db = b.date().unwrap_or("");
                db.cmp(da)
            });
            let total_posts = tag_posts.len();
            let posts_per_page = self
                .config
                .data
                .get("tags")
                .and_then(|v| v.get("posts_per_page"))
                .and_then(|v| v.as_integer())
                .or_else(|| {
                    self.config
                        .data
                        .get("homepage")
                        .and_then(|v| v.get("posts_per_page"))
                        .and_then(|v| v.as_integer())
                })
                .unwrap_or(8) as usize;
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page - 1) / posts_per_page
            };
            for page in 1..=total_pages {
                let file_name = if page == total_pages {
                    "index.html".to_string()
                } else {
                    format!("index{}.html", page)
                };
                urls.push(format!("{}/{}/{}/{}", base, tags_dir_name, tag, file_name));
            }
        }

        // 分类分页（倒分页）
        let mut category_paths: std::collections::HashSet<Vec<String>> =
            std::collections::HashSet::new();
        for post in posts {
            let cats = post.categories();
            if !cats.is_empty() {
                let top_cat = &cats[0];
                if matches!(
                    top_cat.as_str(),
                    "columns"
                        | "column"
                        | "projects"
                        | "project"
                        | "works"
                        | "work"
                        | "friends"
                        | "friend"
                        | "tweets"
                        | "tweet"
                        | "short"
                ) {
                    continue;
                }
                for i in 1..=cats.len() {
                    category_paths.insert(cats[0..i].to_vec());
                }
            }
        }
        let cat_prefix = taxonomies.get_prefix("categories");
        let posts_per_page_cat = self
            .config
            .data
            .get("categories")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(8) as usize;
        for path in category_paths.into_iter() {
            let mut cat_posts: Vec<&Post> = posts
                .iter()
                .filter(|post| {
                    let pc = post.categories();
                    pc.len() >= path.len() && pc[0..path.len()] == path
                })
                .collect();
            cat_posts.sort_by(|a, b| {
                let da = a.date().unwrap_or("");
                let db = b.date().unwrap_or("");
                db.cmp(da)
            });
            let total_posts = cat_posts.len();
            let total_pages = if total_posts == 0 {
                1
            } else {
                (total_posts + posts_per_page_cat - 1) / posts_per_page_cat
            };
            for page in 1..=total_pages {
                let file_name = if page == total_pages {
                    "index.html".to_string()
                } else {
                    format!("index{}.html", page)
                };
                if !cat_prefix.is_empty() {
                    urls.push(format!("{}{}/{}/{}", base, cat_prefix, path.join("/"), file_name));
                } else {
                    urls.push(format!("{}/{}/{}", base, path.join("/"), file_name));
                }
            }
        }

        // 年份归档页
        let mut years: std::collections::HashSet<String> = std::collections::HashSet::new();
        for post in posts {
            if let Some(date) = post.date() {
                if date.len() >= 4 {
                    years.insert(date[0..4].to_string());
                }
            }
        }
        let archives_dir_name = taxonomies.get_dir("archives");
        for year in years.into_iter() {
            urls.push(format!("{}/{}/{}/", base, archives_dir_name, year));
        }

        // 主要静态页面
        let about_rel = taxonomies.about.trim_start_matches('/');
        for static_page in [
            about_rel,
            "search.html",
        ] {
            urls.push(format!("{}/{}", base, static_page));
        }
        
        // 列表概览页目录式 URL
        let list_dirs = [
            taxonomies.get_dir("tweets"),
            taxonomies.get_dir("tags"),
            taxonomies.get_dir("categories"),
            taxonomies.get_dir("archives"),
            taxonomies.get_dir("friends"),
            taxonomies.get_dir("columns"),
            taxonomies.get_dir("projects"),
            taxonomies.get_dir("works"),
        ];
        for list_page in list_dirs {
            if !list_page.is_empty() {
                urls.push(format!("{}/{}/", base, list_page));
            }
        }

        // 生成XML
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        xml.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
        for u in urls {
            xml.push_str(&format!("  <url><loc>{}</loc></url>\n", u));
        }
        xml.push_str("</urlset>\n");

        self.write_file(output_dir.join("sitemap.xml"), &xml)
            .map_err(|e| Error::Other(format!("无法写入Sitemap文件: {}", e)))?;
        println!("Sitemap 已生成：{:?}/sitemap.xml", output_dir);
        Ok(())
    }

    /// 生成年份/月份归档页面
    fn generate_year_archive_pages<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 创建archives目录
        let archives_dir_name = self.config.taxonomies_config().get_dir("archives");
        let archives_dir = output_dir.join(&archives_dir_name);
        std::fs::create_dir_all(&archives_dir)?;

        // 按年份分组文章
        let mut year_posts: std::collections::HashMap<String, Vec<&Post>> =
            std::collections::HashMap::new();

        for post in posts {
            if let Some(date) = post.date() {
                // 从日期中提取年份
                let year = if date.len() >= 4 {
                    date[0..4].to_string()
                } else {
                    continue;
                };

                year_posts.entry(year).or_insert_with(Vec::new).push(post);
            }
        }

        // 为每个年份和月份生成归档页
        for (year, year_post_list) in year_posts {
            // 1. 生成年份概览页：/{archives_dir}/{year}/index.html
            let year_archive_html = self
                .template_engine
                .render_year_archive(&year_post_list, &year, None)?;
            let year_dir = archives_dir.join(&year);
            std::fs::create_dir_all(&year_dir)?;
            let year_file_path = year_dir.join("index.html");

            self.write_file(&year_file_path, &year_archive_html)
                .map_err(|e| Error::Other(format!("无法写入年份归档页 {}: {}", year, e)))?;

            println!("年份归档页已生成：{:?}", year_file_path);

            // 2. 生成月份详情页：/{archives_dir}/{year}/{month}/index.html
            let mut month_posts: std::collections::HashMap<String, Vec<&Post>> =
                std::collections::HashMap::new();
            for post in &year_post_list {
                if let Some(date) = post.date() {
                    if date.len() >= 7 {
                        let month = date[5..7].to_string();
                        month_posts.entry(month).or_insert_with(Vec::new).push(*post);
                    }
                }
            }

            for (month, month_post_list) in month_posts {
                let month_archive_html = self
                    .template_engine
                    .render_year_archive(&month_post_list, &year, Some(&month))?;
                let month_dir = year_dir.join(&month);
                std::fs::create_dir_all(&month_dir)?;
                let month_file_path = month_dir.join("index.html");

                self.write_file(&month_file_path, &month_archive_html)
                    .map_err(|e| Error::Other(format!("无法写入月份归档页 {}-{}: {}", year, month, e)))?;

                println!("月份归档页已生成：{:?}", month_file_path);
            }
        }

        Ok(())
    }

    fn write_paginated_tweets(
        &self,
        tweet_posts: &[&Post],
        target_dir: &Path,
        posts_per_page: usize,
        year: Option<&str>,
        month: Option<&str>,
        root_html_alias: Option<&Path>,
    ) -> Result<()> {
        let total_posts = tweet_posts.len();
        let total_pages = if total_posts == 0 {
            1
        } else {
            (total_posts + posts_per_page - 1) / posts_per_page
        };

        std::fs::create_dir_all(target_dir)
            .map_err(|e| Error::Other(format!("无法创建闲言目录 {:?}: {}", target_dir, e)))?;

        for page in 1..=total_pages {
            let html = self.template_engine.render_tweets_page_with_scope(
                tweet_posts,
                page,
                posts_per_page,
                year,
                month,
            )?;

            if page == total_pages {
                let out_path_index = target_dir.join("index.html");
                self.write_file(&out_path_index, &html).map_err(|e| {
                    Error::Other(format!("无法写入闲言首页文件 {:?}: {}", out_path_index, e))
                })?;
                if let Some(alias_path) = root_html_alias {
                    let _ = self.write_file(alias_path, &html);
                }
                if total_pages > 1 {
                    let out_path_n = target_dir.join(format!("index{}.html", total_pages));
                    self.write_file(&out_path_n, &html).map_err(|e| {
                        Error::Other(format!("无法写入闲言分页文件 {:?}: {}", out_path_n, e))
                    })?;
                }
            } else {
                let out_path = target_dir.join(format!("index{}.html", page));
                self.write_file(&out_path, &html).map_err(|e| {
                    Error::Other(format!("无法写入闲言分页文件 {:?}: {}", out_path, e))
                })?;
            }
        }

        Ok(())
    }

    /// 为闲言（tweets）生成分页页面（倒分页）：最新一页为 index.html，历史分页为 index{n}.html，并生成按年、月归档的闲言分页
    pub fn generate_tweets_pages<P: AsRef<Path>>(&self, posts: &[Post], output_dir: P) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 过滤出所有闲言（通过 layout、categories 或缺少标题的短动态）
        let mut tweet_posts: Vec<&Post> = posts
            .iter()
            .filter(|p| {
                p.is_tweet()
                    || p.data.get("layout").and_then(|v| v.as_str()) == Some("tweet")
                    || p.data.get("layout").and_then(|v| v.as_str()) == Some("short")
                    || p.categories().first().map(|c| c == "tweets" || c == "tweet" || c == "short").unwrap_or(false)
                    || p.title().is_none() || p.title().unwrap_or("").is_empty()
            })
            .collect();

        // 按发布日期降序排序（最新在前）
        tweet_posts.sort_by(|a, b| {
            let da = a.date().unwrap_or("");
            let db = b.date().unwrap_or("");
            db.cmp(da)
        });

        let posts_per_page = self
            .config
            .data
            .get("tweets")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .or_else(|| {
                self.config
                    .data
                    .get("homepage")
                    .and_then(|v| v.get("posts_per_page"))
                    .and_then(|v| v.as_integer())
            })
            .unwrap_or(10) as usize;

        let total_posts = tweet_posts.len();
        let total_pages = if total_posts == 0 {
            1
        } else {
            (total_posts + posts_per_page - 1) / posts_per_page
        };

        let tweets_dir_name = self.config.taxonomies_config().get_dir("tweets");
        let tweets_dir = output_dir.join(&tweets_dir_name);
        let root_alias = output_dir.join(format!("{}.html", tweets_dir_name));

        self.write_paginated_tweets(
            &tweet_posts,
            &tweets_dir,
            posts_per_page,
            None,
            None,
            Some(&root_alias),
        )?;

        // 按年份与月份生成闲言列表页：/{tweets_dir}/{year}/ 与 /{tweets_dir}/{year}/{month}/
        let mut by_year: std::collections::BTreeMap<String, Vec<&Post>> =
            std::collections::BTreeMap::new();
        let mut by_year_month: std::collections::BTreeMap<(String, String), Vec<&Post>> =
            std::collections::BTreeMap::new();

        for &post in &tweet_posts {
            let cats = post.categories();
            let year_opt = cats
                .get(1)
                .filter(|c| c.len() == 4 && c.chars().all(|ch| ch.is_ascii_digit()))
                .cloned()
                .or_else(|| {
                    post.date()
                        .filter(|d| d.len() >= 4 && d[0..4].chars().all(|ch| ch.is_ascii_digit()))
                        .map(|d| d[0..4].to_string())
                });

            if let Some(year) = year_opt {
                by_year.entry(year.clone()).or_default().push(post);

                let month_opt = cats
                    .get(2)
                    .filter(|c| c.len() == 2 && c.chars().all(|ch| ch.is_ascii_digit()))
                    .cloned()
                    .or_else(|| {
                        post.date()
                            .filter(|d| d.len() >= 7 && d[5..7].chars().all(|ch| ch.is_ascii_digit()))
                            .map(|d| d[5..7].to_string())
                    });

                if let Some(month) = month_opt {
                    by_year_month.entry((year, month)).or_default().push(post);
                }
            }
        }

        for (year, year_list) in &by_year {
            let year_dir = tweets_dir.join(year);
            self.write_paginated_tweets(year_list, &year_dir, posts_per_page, Some(year), None, None)?;
        }

        for ((year, month), month_list) in &by_year_month {
            let month_dir = tweets_dir.join(year).join(month);
            self.write_paginated_tweets(
                month_list,
                &month_dir,
                posts_per_page,
                Some(year),
                Some(month),
                None,
            )?;
        }

        println!("已生成闲言分页页面：路径模式 /{}/index[.N].html 共 {} 篇，{} 页", tweets_dir_name, total_posts, total_pages);
        Ok(())
    }

    /// 仅为指定年份集合生成归档页面，并输出详细路径日志
    fn generate_year_archive_pages_for<P: AsRef<Path>>(
        &self,
        posts: &[Post],
        years: &std::collections::HashSet<String>,
        output_dir: P,
    ) -> Result<()> {
        let output_dir = output_dir.as_ref();

        let archives_dir_name = self.config.taxonomies_config().get_dir("archives");
        let archives_dir = output_dir.join(&archives_dir_name);
        std::fs::create_dir_all(&archives_dir)?;

        let mut year_posts: std::collections::HashMap<String, Vec<&Post>> =
            std::collections::HashMap::new();
        for post in posts {
            if let Some(date) = post.date() {
                if date.len() >= 4 {
                    let y = &date[0..4];
                    if years.contains(y) {
                        year_posts
                            .entry(y.to_string())
                            .or_insert_with(Vec::new)
                            .push(post);
                    }
                }
            }
        }

        for (year, list) in year_posts {
            // 1. 年份概览页
            let html = self.template_engine.render_year_archive(&list, &year, None)?;
            let year_dir = archives_dir.join(&year);
            std::fs::create_dir_all(&year_dir)?;
            let file_path = year_dir.join("index.html");
            self.write_file(&file_path, &html)
                .map_err(|e| Error::Other(format!("无法写入年份归档页 {}: {}", year, e)))?;
            let rel = file_path.strip_prefix(output_dir).unwrap_or(&file_path);
            println!("年份重建: {} -> /{}", year, rel.to_string_lossy());

            // 2. 月份详情页
            let mut month_posts: std::collections::HashMap<String, Vec<&Post>> =
                std::collections::HashMap::new();
            for post in &list {
                if let Some(date) = post.date() {
                    if date.len() >= 7 {
                        let month = date[5..7].to_string();
                        month_posts.entry(month).or_insert_with(Vec::new).push(*post);
                    }
                }
            }

            for (month, month_post_list) in month_posts {
                let month_html = self
                    .template_engine
                    .render_year_archive(&month_post_list, &year, Some(&month))?;
                let month_dir = year_dir.join(&month);
                std::fs::create_dir_all(&month_dir)?;
                let month_file_path = month_dir.join("index.html");
                self.write_file(&month_file_path, &month_html)
                    .map_err(|e| Error::Other(format!("无法写入月份归档页 {}-{}: {}", year, month, e)))?;
                let rel_month = month_file_path.strip_prefix(output_dir).unwrap_or(&month_file_path);
                println!("月份重建: {}-{} -> /{}", year, month, rel_month.to_string_lossy());
            }
        }

        Ok(())
    }

    /// 增量构建网站：仅渲染 last_build_time 之后修改的文章页面，派生页全量刷新
    pub fn build_incremental<P: AsRef<Path>, Q: AsRef<Path>>(
        &self,
        md_dir: P,
        output_dir: Q,
    ) -> Result<()> {
        let md_dir = md_dir.as_ref();
        let output_dir = output_dir.as_ref();

        println!("正在进行增量构建...");

        // 确保输出目录存在（不清理）
        if !output_dir.exists() {
            std::fs::create_dir_all(output_dir)?;
        }

        // 写出二进制内置的主题静态资源（覆盖更新），再拷贝本地以覆盖
        crate::utils::write_embedded_theme_static(output_dir)?;
        let runtime_paths = crate::utils::RuntimePathsBuilder::new()
            .md_dir(md_dir)
            .theme_name(self.config.theme_name())
            .build();
        let theme_static_dir = runtime_paths.theme_static_dir;
        if theme_static_dir.exists() {
            copy_dir_recursive(&theme_static_dir, output_dir)?;
        }

        // 递归复制源目录下的所有非 Markdown 且非隐藏文件，保持相对路径（增量模式也执行，并在配置了分类法别名时同步复制到别名目录）
        crate::utils::copy_non_md_recursive_preserve_paths(md_dir, output_dir, Some(&self.config.taxonomies_config()))?;

        // 列出所有文章（用于派生页计算，根据环境决定是否包含草稿）
        let posts = PostParser::list_posts_with_config(md_dir, self.should_include_drafts(), Some(&self.config))?;

        // 首次构建时生成侧边栏数据（可手动编辑）
        crate::utils::ensure_sidebar_data(md_dir, &posts)?;

        // 读取 last_build_time -> epoch（使用 NaiveDateTime 解析，并按本地时区转换）
        let last_build_epoch: i64 = {
            let build_path = crate::utils::resolve_build_toml_path_read(md_dir);
            if !build_path.exists() {
                0
            } else if let Ok(content) = std::fs::read_to_string(&build_path) {
                if let Ok(root) = content.parse::<toml::Value>() {
                    if let Some(s) = root.get("last_build_time").and_then(|v| v.as_str()) {
                        if let Ok(naive) =
                            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                        {
                            if let Some(dt) = naive.and_local_timezone(chrono::Local).single() {
                                dt.timestamp()
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                0
            }
        };

        // 过滤出修改过的文章
        let changed_posts: Vec<&Post> = posts
            .iter()
            .filter(|p| p.modified_epoch().unwrap_or(0) > last_build_epoch)
            .collect();

        println!(
            "检测到修改文章 {} 篇（自 {} 之后）",
            changed_posts.len(),
            if last_build_epoch == 0 {
                "初始构建".to_string()
            } else {
                chrono::Local
                    .timestamp_opt(last_build_epoch, 0)
                    .single()
                    .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|| last_build_epoch.to_string())
            }
        );

        // 渲染被修改的文章
        for &post in &changed_posts {
            // 如果是站点首页对应的 README.md (categories为空且slug为index)，则跳过
            if post.categories().is_empty() && post.slug() == Some("index") {
                continue;
            }
            let post_html = self.template_engine.render_post(post, &posts)?;

            if let Some(url) = post.url() {
                let rel_path = url.trim_start_matches('/');
                let out_path = output_dir.join(rel_path);

                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                self.write_file(&out_path, &post_html)
                    .map_err(|e| Error::Other(format!("无法写入文章文件 {:?}: {}", out_path, e)))?;
            }
        }

        // 计算受影响集合
        let mut changed_tags: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut changed_categories: std::collections::HashSet<Vec<String>> =
            std::collections::HashSet::new();
        let mut changed_years: std::collections::HashSet<String> = std::collections::HashSet::new();

        for p in &changed_posts {
            for t in p.tags() {
                changed_tags.insert(t.clone());
            }
            let cats = p.categories();
            if !cats.is_empty() {
                for i in 1..=cats.len() {
                    changed_categories.insert(cats[0..i].to_vec());
                }
            }
            if let Some(date) = p.date() {
                if date.len() >= 4 {
                    changed_years.insert(date[0..4].to_string());
                }
            }
        }

        // 统计全集用于首页与一些模板数据
        let all_tags = PostParser::collect_tags(&posts);
        let all_categories = PostParser::generate_hierarchical_categories(&posts);

        let posts_per_page = self
            .config
            .data
            .get("homepage")
            .and_then(|v| v.get("posts_per_page"))
            .and_then(|v| v.as_integer())
            .unwrap_or(10) as usize;
        let total_pages = (posts.len() + posts_per_page - 1) / posts_per_page;

        // 仅重建受影响的首页分页页码
        let mut posts_sorted: Vec<&Post> = posts.iter().collect();
        posts_sorted.sort_by(|a, b| {
            let da = a.date().unwrap_or("");
            let db = b.date().unwrap_or("");
            db.cmp(da)
        });
        let mut affected_pages: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for cp in &changed_posts {
            let cs = cp.slug().unwrap_or("");
            let cc = cp.categories();
            if let Some(pos) = posts_sorted
                .iter()
                .position(|p| p.slug().unwrap_or("") == cs && p.categories() == cc)
            {
                let page = total_pages.saturating_sub(pos / posts_per_page).max(1);
                affected_pages.insert(page);
            } else {
                affected_pages.insert(total_pages);
            }
        }
        // 如果总页数增加，需要补充新增的 indexN.html 页
        let mut existing_max_n: usize = 0;
        if let Ok(rd) = std::fs::read_dir(output_dir) {
            for entry in rd.flatten() {
                let name_os = entry.file_name();
                if let Ok(name) = name_os.into_string() {
                    if let Some(rest) = name
                        .strip_prefix("index")
                        .and_then(|s| s.strip_suffix(".html"))
                    {
                        if let Ok(n) = rest.parse::<usize>() {
                            existing_max_n = existing_max_n.max(n);
                        }
                    }
                }
            }
        }
        let expected_max_n = total_pages;
        if expected_max_n > existing_max_n {
            for n in (existing_max_n + 1)..=expected_max_n {
                affected_pages.insert(n);
            }
        }
        // 如果 index.html 不存在，也需要补充生成
        if !output_dir.join("index.html").exists() {
            affected_pages.insert(total_pages);
        }
        if !affected_pages.is_empty() {
            self.generate_index_pages_for(
                &posts,
                &all_tags,
                &all_categories,
                &affected_pages,
                output_dir,
            )?;
        }

        // 仅生成受影响标签分页
        if !changed_tags.is_empty() {
            // 当新标签首次出现时，更新标签总览页
            let taxonomies = self.config.taxonomies_config();
            let tags_dir_name = taxonomies.get_dir("tags");
            let mut need_tags_overview = false;
            for tag in &changed_tags {
                let dir = output_dir.join(&tags_dir_name).join(tag);
                if !dir.exists() {
                    need_tags_overview = true;
                    break;
                }
            }
            if need_tags_overview {
                let tags_html = self.template_engine.render_tags(&posts, &all_tags)?;
                let tags_dir = output_dir.join(&tags_dir_name);
                std::fs::create_dir_all(&tags_dir)?;
                self.write_file(tags_dir.join("index.html"), &tags_html)
                    .map_err(|e| Error::Other(format!("无法写入 {}/index.html 标签页: {}", tags_dir_name, e)))?;
                self.write_file(output_dir.join(format!("{}.html", tags_dir_name)), &tags_html)
                    .map_err(|e| Error::Other(format!("无法写入 {}.html 标签页: {}", tags_dir_name, e)))?;
            }
            self.generate_tag_pages_for(&posts, &changed_tags, output_dir)?;
        }

        // 生成专栏标签分类页面
        self.generate_columns_tag_pages(&posts, output_dir.as_ref())?;

        // 仅生成受影响分类分页（含祖先路径）
        if !changed_categories.is_empty() {
            self.generate_category_pages_for(&posts, &changed_categories, output_dir)?;
        }

        // 仅生成受影响年份归档页
        if !changed_years.is_empty() {
            self.generate_year_archive_pages_for(&posts, &changed_years, output_dir)?;
        }

        // 增量模式下生成/更新闲言页面
        self.generate_tweets_pages(&posts, output_dir)?;

        // 静态导航页（about、friends、search、404）在增量模式下不变更时跳过重建

        self.generate_search_index(&posts, output_dir)?;

        let rss_enabled = self
            .config
            .data
            .get("features")
            .and_then(|v| v.get("rss"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if rss_enabled {
            self.generate_rss(&posts, output_dir)?;
        }

        let sitemap_enabled = self
            .config
            .data
            .get("features")
            .and_then(|v| v.get("sitemap"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if sitemap_enabled {
            self.generate_sitemap(&posts, output_dir)?;
        }

        // --- 增量重构核心增强：清理不再存在的文章页面 ---
        self.clean_stale_outputs(output_dir, &posts)?;

        // 更细致的集合日志
        if !changed_tags.is_empty() {
            let mut tags_list: Vec<&String> = changed_tags.iter().collect();
            tags_list.sort();
            let joined = tags_list.iter().fold(String::new(), |mut acc, s| {
                if !acc.is_empty() {
                    acc.push_str(", ");
                }
                acc.push_str(s);
                acc
            });
            println!("受影响标签 {} 个：{}", tags_list.len(), joined);
        }
        if !changed_categories.is_empty() {
            let mut cat_list: Vec<String> =
                changed_categories.iter().map(|p| p.join("/")).collect();
            cat_list.sort();
            println!(
                "受影响分类路径 {} 个：{}",
                cat_list.len(),
                cat_list.join(", ")
            );
        }
        if !changed_years.is_empty() {
            let mut years_list: Vec<&String> = changed_years.iter().collect();
            years_list.sort();
            let joined = years_list.iter().fold(String::new(), |mut acc, s| {
                if !acc.is_empty() {
                    acc.push_str(", ");
                }
                acc.push_str(s);
                acc
            });
            println!("受影响年份 {} 个：{}", years_list.len(), joined);
        }
        println!("增量构建完成！已更新文章与受影响派生页。");
        Ok(())
    }

    /// 清理输出目录中的陈旧 HTML 文件（不再属于当前文章集合的文章页面）
    fn clean_stale_outputs<P: AsRef<Path>>(&self, output_dir: P, posts: &[Post]) -> Result<()> {
        let output_dir = output_dir.as_ref();

        // 1. 收集所有当前活跃文章的预期相对路径
        let mut active_article_paths = std::collections::HashSet::new();
        for post in posts {
            if let Some(url) = post.url() {
                let rel_path = url.trim_start_matches('/').to_string();
                active_article_paths.insert(rel_path);
            }
        }

        // 2. 定义系统级保留页面关键词与完全匹配项
        let taxonomies = self.config.taxonomies_config();
        let mut system_pages: std::collections::HashSet<String> = [
            "index.html",
            "search.html",
            "404.html",
            "404/index.html",
            "robots.txt",
            "sitemap.xml",
            "search.json",
            "rss.xml",
            "atom.xml",
            "tags/index.html",
            "tags.html",
            "categories/index.html",
            "categories.html",
            "archives/index.html",
            "archives.html",
            "friends/index.html",
            "friends.html",
            "columns/index.html",
            "columns.html",
            "projects/index.html",
            "projects.html",
            "works/index.html",
            "works.html",
            "about.html",
        ].iter().map(|s| s.to_string()).collect();

        for key in &["tweets", "tags", "categories", "archives", "friends", "columns", "projects", "works"] {
            let dir = taxonomies.get_dir(key);
            if !dir.is_empty() {
                system_pages.insert(format!("{}/index.html", dir));
                system_pages.insert(format!("{}.html", dir));
            }
        }
        system_pages.insert(taxonomies.about.trim_start_matches('/').to_string());

        // 3. 递归扫描输出目录
        for entry in walkdir::WalkDir::new(output_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.path();
            let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");

            // 仅对 .html 文件执行文章清除比对
            if !file_name.ends_with(".html") {
                continue;
            }

            // 获取相对于 output_dir 的路径字符串
            let rel_path_os = path.strip_prefix(output_dir).unwrap_or(path);
            let rel_path = rel_path_os.to_string_lossy().to_string();
            // 调试日志
            println!("正在检查文件: {}, 相对路径: {}", file_name, rel_path);

            // 系统级保留页直接跳过
            if system_pages.contains(&rel_path) {
                continue;
            }

            // 分页页面 (如 index2.html, index3.html) 及主题内置分页模式保留
            if file_name.starts_with("index") {
                continue;
            }

            // 检查目录结构中的特殊模式（如 tags/xxx/index.html 或 categories/xxx/index.html）
            // 这些由 generate_tag_pages 等生成，虽包含 index 但不在根目录，一并保留
            if file_name == "index.html" {
                continue;
            }

            // 如果不在活跃文章列表中，则是源文件已删除的陈旧残留，执行物理回收
            if !active_article_paths.contains(&rel_path) {
                println!("检测到过时内容，正在清理残留 HTML: {}", rel_path);
                let _ = std::fs::remove_file(path);
            }
        }

        Ok(())
    }
}
