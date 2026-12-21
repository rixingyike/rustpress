## [0.2.6] - 2026-12-21

- feat: 新增 `publish` 命令与发布清单机制，支持将独立仓库中的图文、图录与拆书内容发布到博客
- feat: 新增 `new-column` 命令支持快速创建专栏
- feat: 统一站点分类法完整路径（`projects`、`columns`、`works`、`twitters`、`tags`、`categories`、`archives`），完善 `/404/` 与 `/about.html` 快速访问链接
- feat: 为闲言新增按年/月归档列表页（`/twitters/{year}/`、`/twitters/{year}/{month}/`）并修正面包屑链接
- perf: 移除 `alpine.min.js` 依赖并统一为 jQuery；搜索索引 `/search.json` 改为按需懒加载，图片启用 `loading="lazy"`
- perf: 静态服务按资源类型返回差异化 `Cache-Control` 缓存头（图片/字体 7 天、CSS/JS 1 小时、JSON/XML 5 分钟，HTML/API 保持 `no-store`）
- refactor: 移除列表页中的评论/点赞/收藏统计展示与批量 GitHub Issue 请求，单页保留基于 GitHub Issue 的评论与点赞数字统计

---

## [Unreleased] - 2026-08-31

- ci: simplify rustpress workflow to standard rust CI
- ci: add condition check and test step in deploy.yml
- fix: sync base.html, columns.html and source/config.toml for draft badges

---

## [Unreleased] - 2026-08-31

- ci: simplify rustpress workflow to standard rust CI
- ci: add condition check and test step in deploy.yml
- fix: sync base.html, columns.html and source/config.toml for draft badges
- docs: update README with concise advantages, demo and documentation links

---

## [Unreleased] - 2026-08-30

- update: 2026-08-15 20:46:12

---

## [Unreleased] - 2026-07-16

- chore: pre-release auto commit 2026-07-16T22:12:15+08:00
- chore: pre-release auto commit 2026-07-16T22:10:57+08:00

---

## [Unreleased] - 2026-07-16

- chore: pre-release auto commit 2026-07-16T22:10:57+08:00

---

## [Unreleased] - 2026-07-16



---

## [Unreleased] - 2026-07-08

- fix: restore local static assets by correcting gitignore and templating

---

## [0.2.0] - 2026-07-07

- 重构：数据源目录结构调整，引入 columns/works/friends/tweets 等新模块
- 重构：引入 themes/light 新主题系统
- 重构：升级大版本至 0.2.x，架构优化

---

## [Unreleased] - 2026-03-16

- chore: pre-release auto commit 2026-03-16T10:42:45+08:00
- chore: pre-release auto commit 2026-03-16T10:35:05+08:00
- docs: finalize CHANGELOG.md for v0.1.29

---

## [Unreleased] - 2026-03-16

- chore: pre-release auto commit 2026-03-16T10:35:05+08:00
- docs: finalize CHANGELOG.md for v0.1.29

---

## [Unreleased] - 2026-03-16

- docs: finalize CHANGELOG.md for v0.1.29

---

## [Unreleased] - 2026-03-16

- docs: finalize CHANGELOG.md for v0.1.29

---

## [0.1.29] - 2026-03-09

- feat: 支持项目图标使用 Emoji 渲染（智能区分图片路径与 Emoji）
- feat: 补全缺失的静态资源（赞助二维码、公益活动图片）到主题目录
- feat: 优化 `init` 命令初始化逻辑：
    - 废弃 `posts` 目录，引导使用 `blog`
    - `blog` 默认按年份子目录组织，示例文章按数字递增
    - `docs` 增加带有章节编号（如 1.1, 1.2.1）的缩进示例
- fix: 修正 `test_blog` 下 `build.sh` 和 `dev.sh` 的工作目录跳转逻辑，支持从根目录启动

---

## [Unreleased] - 2026-03-08

- chore: pre-release auto commit 2026-03-08T22:07:13+08:00
- 自动提交: 2026-02-27_15:58:29

---

## [Unreleased] - 2026-03-08

- 自动提交: 2026-02-27_15:58:29

---

## [Unreleased] - 2026-03-08

- 自动提交: 2026-02-27_15:58:29

---

## [Unreleased]

---

## [0.1.27] - 2026-02-25

- fix(dev): `index.html` missing during incremental hotreload when `public` directory is partially cleaned
- chore: update `dev.sh` to fully delete `public` instead of only its contents

## [0.1.23] - 2026-02-19

- feat: implement static-friendly OAuth callback (`/callback.html`) with manual token fallback
- fix: rewrite comment system to use client-side GitHub API calls for static site compatibility
- fix: resolve 404 error on OAuth callback by adding dedicated callback page

## [0.1.22] - 2026-02-19

- feat: support project listing page generation via `layout: projects`
- feat: add `project` layout for showcasing software projects
- feat: implement plugin system architecture for extensible features
- feat: add automated projects page generation
- chore: add "Projects" link to main navigation

## [0.1.21] - 2026-01-07

- chore: update author info and remove legacy jQuery
- feat: implement technical SEO (robots.txt, meta tags, json-ld)

---

## [Unreleased] - 2026-01-03

- fix: refine frontmatter regex and add test for issue 2
- feat: enhance frontmatter parsing robustness and add regression test

---

## [Unreleased] - 2025-12-26



---

## [Unreleased] - 2025-12-26

- 自动提交: 2025-12-26_13:09:41
- 自动提交: 2025-12-14_14:33:50
- 自动提交: 2025-12-12_23:20:12
- 自动提交: 2025-11-06_16:28:08
- 自动提交: 2025-11-06_15:38:42
- 自动提交: 2025-11-06_15:15:39

---

