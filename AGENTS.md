# AGENTS.md

## Git 工作流约定

- 只向 GitHub fork `origin`（https://github.com/pengwen135/ashell.git）推送，`main` 跟踪 `origin/main`。不推送 Gitee。
- `upstream`（https://github.com/vcqr/ashell.git）仅供拉取源码，禁止推送。发布、更新和 CLI 资产仅使用 fork。
- 提交说明使用中文，遵循 `feat: / fix: / chore:` 前缀的既有风格。
- 提交说明要简介明了，长度控制在 10-30 个字（不含前缀），一句话说清改动即可，不在正文里展开细节。
