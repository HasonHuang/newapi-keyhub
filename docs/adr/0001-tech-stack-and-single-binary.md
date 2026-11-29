# ADR 0001：技术栈与单一可执行文件

- 状态：已接受
- 日期：2026-11-28

## 背景

交付物必须是一个可执行文件。前端必须使用原生 HTML、CSS 和 JavaScript。服务需要定时任务、HTTP API、SQLite 持久化和 NewAPI 调用。

## 决策

1. 后端使用 Rust 2024 版。
2. HTTP 服务使用 axum 和 tokio。
3. 持久化使用 rusqlite，并启用 bundled SQLite。数据库文件运行时生成。
4. NewAPI 调用使用 reqwest，并启用 rustls。这样不依赖系统 OpenSSL。
5. 前端资源使用 `include_str!` 嵌入二进制。
6. 不引入前端构建链。浏览器直接加载静态资源。

## 结果

- 交付物是一个二进制文件。运行时只需要一个可写目录存放 SQLite 文件。
- 前端修改后必须重新编译。
- 二进制体积约 15–25 MB。
- Docker 镜像只包含二进制、CA 证书和时区数据。

## 备选方案

- SQLx：需要更多编译时间。本服务查询简单，不需要异步数据库。
- native-tls：Linux 上需要 OpenSSL 动态库。不满足单一文件目标。
- 前端框架：需要 Node 构建链。与原生前端要求冲突。
