# Contributing to ma3（中文）

> 英文默认版：[CONTRIBUTING.md](CONTRIBUTING.md)

感谢贡献。当前设计见 [`docs/v2/`](docs/v2/README.md)，改动行为前请先阅读。

## 语言政策

- 源码与注释使用英文。
- 默认文档为英文；中文文档使用同目录的 `*.zh.md`。
- 行为变更时先更新英文文档。

## 开发流程

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

测试要求 `DATABASE_URL` 指向安装了 `pgvector` 的 PostgreSQL。

新增或修改 `sqlx::query!` 时，重新生成离线查询数据，确保 CI 无库也能编译：

```bash
cargo sqlx prepare --workspace
```

并提交生成的 `.sqlx/` 目录。

## Pull requests

1. 保持改动聚焦，尽量提交小 PR。
2. 提交前运行 fmt、clippy 与测试。
3. 行为或 API 变更同步更新 `docs/v2/` 下的英文文档。
4. 架构变更需在 `docs/v2/` 决策日志中记录。
5. 不要提交密钥或 `deploy.*.env` 文件。
6. 填写 PR 模板，必要时关联 issue。

## 许可

贡献按 Apache License 2.0（`LICENSE`）授权。
