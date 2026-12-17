# BDM 远程只读图库（bdm-read-v1）

`bdm remote-read` 是可选客户端。它只获取**当前图库**的状态、概要页、变更页和按需 JPEG 预览。默认不启用，也没有常驻端口。不能读取原始文件、历史裁剪、私有路径、模型配置、自由文本、租约或凭据；不能代理 CLI、MCP、SQL、审核、下载、远程写入或 GPU 工作。不要通过共享盘打开远端 SQLite。

## 使用条件

由管理员在已有的、明确授权的 SSH 环境中预先配置专用只读身份、主机密钥和名为 `bdm-read-v1` 的固定子系统。服务端子系统的程序和以下三个绝对路径必须由管理员固定，**不是客户端选项**。只给该身份开放相应图库，禁止该身份运行任意命令、申请交互式 shell 或转发连接。仅配置子系统名称并不会自动限制 SSH 账户权限。认证、撤销、连接审计、超时及并发上限由 SSH 和服务端账户管理。请先在隔离库验证权限和资源限额；BDM 不创建账号、管理密钥或安装服务。

```text
bdm remote-read-serve --catalog ABS_DB --project-root ABS_DIR --library-root ABS_LIBRARY
```

该进程收一个 JSON 请求，读到 EOF 后处理并退出。它使用现有、已经初始化的 SQLite 只读连接，不自动升级、修复或开启写入，拒绝 `--allow-writes`。预览沿用当前图片 SHA、根目录、解码预算和等比例缩小逻辑；读取前后均确认未进入回收站。它不生成 Agent 工作租约、裁剪回执，也不解锁任何写操作。不要将该入口用于需要区分同一图库内不同用户权限的多租户服务。事件页包含全库失效通知的对象号和操作类别，包括被隔离的对象，不携带图片路径或文本。

客户端只接受预先配置、可信的 OpenSSH 主机别名（`bdm-` 开头，5–64 个 ASCII 字母、数字或连字符）。使用系统 OpenSSH（Unix /usr/bin/ssh，Windows 系统 OpenSSH）；禁用交互、转发和连接复用，严格核对已知主机，连接超时 10 秒，一次调用最长 120 秒，不自动重试。请求走 stdin，别名不用于拼接远端命令。只有 CLI 显式 `--host` 或在桌面端手动请求时才会发起连接。不要让不可信输入控制本机 SSH 配置或别名。

## 桌面端只读浏览

在 **设置 → 远程图库 · 只读** 输入受信任的 SSH 别名，点击「连接并浏览」。首次请求读取目录标记和 16 项摘要页；上一页、下一页和刷新按原目录标记请求，目录标记失效需要「断开并清空」后重连。缺失文件可能造成空页，若有下一页仍可继续。最多保留最近 64 个返回游标。

点击「缩略图」或「查看大图」才会取图，长边分别不超过 320 和 1280，按原比例缩小。仅缓存当前页请求过的缩略图和一张大图；换页、刷新、请求失败或断开后清空图像。失败不推进游标。显示的是上次成功读取的摘要，不是实时订阅。每次只有一项后台读取操作，不保存连接凭据、别名或图片，不会自动连接、下载原图或修改任一图库。只读浏览与 Agent 审核证据无关。

## CLI 操作

以下示例的别名仅为占位。保存每个请求为 UTF-8 JSON 文件，替换实际的目录标记和 SHA。请求最长 4096 字节；元数据头不超过 64 KiB，JPEG 不超过 8 MiB。

1. 获取标记和游标上界。此状态仅表示读取接口可用，不代表下载 daemon 正在运行。

```json
{"version":1,"query":{"op":"status"}}
```

```text
bdm remote-read --host bdm-lab --input status.json
```

2. 复制返回的顶层 `catalog`。它是不含路径的 SHA-256 目录标记，绑定数据库文件身份和配置的图库根路径，**不是认证凭据**。以 `result.head` 作为本次开始重建本地视图之前的事件游标。

```json
{"version":1,"query":{"op":"list","catalog":"CATALOG","after_id":0,"limit":24}}
```

每次取 1–64 个 ID 的有界页。按 `result.next_after_id` 续取，直到 null；文件缺失或根目录不匹配可能导致空页但仍有下一页。每个元素只含 `id`、`sha256`、`dimensions`、`keep`。这些是可供浏览的逐页摘要，不是冻结的数据集快照。

3. 请求缩略图或高清预览（长边 256–1536，不放大）：

```json
{"version":1,"query":{"op":"preview","catalog":"CATALOG","media_id":12,"sha256":"CURRENT_IMAGE_SHA256","max_edge":384}}
```

```text
bdm remote-read --host bdm-lab --input preview.json --output C:\Temp\bdm-12.jpg
```

输出必须是尚不存在的绝对 .jpg/.jpeg 路径。客户端先核对请求摘要、目录标记、图片 ID、当前图 SHA、预览边界、字节长度和 JPEG SHA，再在目标目录暂存并以不覆盖模式发布。JPEG 摘要校验不是数字签名；仅使用可信的已认证服务端。图像内容变化后须刷新列表重新读取 SHA。

4. 补齐断线或分页期间的提交：

```json
{"version":1,"query":{"op":"changes","catalog":"CATALOG","after":123,"limit":64}}
```

`after` 为上次已完整处理的游标，`limit` 为 1–256。沿用本地 CLI/MCP 的 `head/next_cursor/snapshot_required/events`。按事件 ID 去重、按对象合并；例如刷新媒体第 N 项可请求 `list` 的 `after_id=N-1,limit=1` 并核对 ID，相同才更新，否则移出当前视图。只有在处理完事件后才保存 `next_cursor`，直到追上 `head`。**连接中断不推进游标**；重连后用相同目录标记和旧游标重试。如果标记改变、游标失效或出现 `snapshot_required`，重新从第 1 步构建并再回放，而不是直接跳到新 head。不能识别文件身份的存储卷拒绝服务；原地还原库或切换 SSH 目标时必须主动清除旧游标。该协议没有常驻订阅、客户端持久化或自动重连管理器。

## 本机复验

服务端 stdout 为单行 UTF-8 JSON + LF + 可选 JPEG 原始字节，不应经过文本转换。用 `bdm remote-read --reply-stdin --input request.json` 也可校验来自可信本地二进制管道的整帧；预览仍需 `--output`。此接口与 `--host` 互斥，不发起网络连接，也不为管道提供认证。

```text
cargo test --locked -p bdm-infrastructure --lib remote::
cargo test --locked -p bdm-desktop pages::remote::
cargo test --locked -p bdm-agent --test remote
```

这些测试通过合成 PNG、真 SQLite 和无窗口 egui 验证桌面浏览路径，并检查 SSH 参数、实际 BDM 进程间接力、游标补齐、回收隔离与文件完整性。它们没有登录真实 SSH 服务，不是跨设备联网、真实权限配置或远程 GUI 验收。
