# BDM 批次迁移

批次指 Agent 工作台中已有的「筛选与标注」任务（使用任务 ID，不是图集或下载 ID）。
在筛选已经进入审图后，暂停或关闭正在修改源图库的 BDM / Agent，再导出。
如果还有未核实的 Google 上传、正在写入的处理步骤或未修复的图像事务，请先处理。

Windows 桌面端从「设置 → 魔搭备份 → 批次迁移」打开。便携包不自带 Python；桌面按钮和命令行都需要本机 Python 3.10+。先选导出、从 JSON／目录导入、仓库备份或从仓库恢复，再填写路径。导入通过校验后，点「打开恢复的批次」才切换图库。仓库模式复用已保存的私有数据集和令牌；离线模式不需要令牌。

## 磁盘空间

导出时会先在目标盘复制并精简源数据库；请为数据库重建和本批次的文件预留空间。
离线导入和仓库恢复都在接收目录所在盘暂存并校验，仓库恢复不再先下载一整份到系统临时目录。
仓库备份只逐个暂存文件和回读校验，优先使用导出目录的上级目录；空间不足或只读时再尝试系统临时目录。
传输前会估算所需空间，实际用量还受文件系统和 SQLite 日志影响。失败后请检查剩余空间再重试。

## 离线导出 / 导入

在解压后的便携版目录里运行（另需 Python 3.10+）：

```powershell
python scripts/portable_batch.py export --data "D:\BDM\data" --job 36 --destination "D:\transfer\batch-36"
python scripts/portable_batch.py import --bundle "D:\transfer\batch-36\batch.json" --destination "D:\BDM\received-36"
.\bdm-desktop.exe --received-data "D:\BDM\received-36"
```

也可给 `--bundle` 传整个导出目录。迁移时复制整个目录，不要只复制 batch.json。
包里有清单、精简后的 SQLite、原图、现用图（包含裁剪后的像素）、缩略图和已有文本等文件。
同一批次的任务 ID、图片 ID、阶段、人工接力标记、已有审核及 BDM 已记录的标注版本随包迁移。
它不是所有历史像素的逐步回放；不会凭空生成 BDM 未保留的版本。
导入写到一个新的独立图库，不覆盖或合并现有图库。原来运行中的任务在新图库中先暂停，确认后再继续。
旧机器的领取凭证、机器锁、API Key 和 ModelScope Token 不会迁移；恢复本身不会重跑模型。

外部 MCP 不随桌面切换。请把新会话的 `--catalog` 指向接收目录的 `catalog.sqlite3`，`--library-root` 指向同一接收目录下的 `library`，再继续任务。不要用相同任务 ID 判断连接的是哪一份图库。

恢复时，多份来源图库统一放到接收目录的 `library` 下。若用了额外图库目录，导出时可重复传 `--library "D:\extra-library"`。
只导入你信任的来源；文件校验用于检测缺失或损坏，不证明来源可信。

## 私有魔搭仓库备份 / 导入

先给本机 Python 安装原有魔搭备份所用的 SDK，再用本机环境变量 `MODELSCOPE_TOKEN` 提供 Token。
只支持私有魔搭数据集。仓库保留按文件指纹寻址的内容；整批校验后才发布可恢复的 JSON，不替换全库备份指针。

```powershell
python scripts/portable_batch.py repo-backup --bundle "D:\transfer\batch-36" --dataset owner/private-dataset
python scripts/portable_batch.py repo-import --id "<上一步输出的 batch_id>" --dataset owner/private-dataset --destination "D:\BDM\received-36"
```

如果只带走了 `batch.json`，且相同批次已经备份到私有仓库，可把 `--id` 换成
`--manifest "D:\transfer\batch.json"`。恢复会用该 JSON 校验仓库版本和文件，不访问图片的原始下载站。
只拿 JSON 又没有对应资产时，无法恢复图像。
