# A11 训练数据独立复验

状态：**PARTIAL**。只使用临时合成图库；不运行模型、不联系图源、不操作真实数据。以下结果不是 Windows、GUI 或最终 V5 候选验收。仅改动验收用例；没有修改业务源码。

## 运行记录

- 云端 Linux x86_64，Python 3.12，Debug。实际 CLI 来自 `bf3cfeeae17a6d9b437e74c6c86fc88a29429304`（#107），可执行文件 SHA-256：`281a11bbadb8732b8d8b82cdc0a1b16633200925bbabd439126787dd604f390d`；与本轮基线 `465a40bf9282097e56752b4b4f20fc144ffdcef7` 的差别仅限压测脚本和测试，不是最终集成版。设置 `BDM_TEST_BIN` 为该版本 CLI 的绝对路径。
- `python3 -m unittest discover -s tests -p 'test_mixed_import_runtime.py' -v`：1/1，78.784 s。1,000 个输入：800 新图有 TXT、50 新图缺 TXT、100 个重复同文本、30 个重复异文本、20 个损坏；旧 `import_local` 生成 850，复用 130，重放 980 个可读文件新增 0。2,190 个输入文件哈希均未改变。980 个不同 SHA 对应 980 份受管原件，合计 95,225 字节（文件系统分配 4,014,080 字节）。同一图片在 100 个虚拟集合各有一个关系；删除一个集合后余 99 个，四套独立 Caption 未相互覆盖。SQLite quick_check 与 foreign_key_check 正常。**30 对冲突是夹具真值，不代表旧命令识别或导入了 TXT；该命令按旧约定保留源文件。**
- `python3 -m unittest discover -s tests -p 'test_recipe_runtime.py' -v`：2/2，3.541 s。历史断点复验：第一分片发布后强制结束进程、检查无最终清单、重启并核验输出 SHA 与分区。新增消费侧验收：从实际清单定位导出的图片和 TXT，确认二者与受管文件不是同一文件，在训练目录独立改写后重读原件 SHA 和人工审核标签字节，原库均不变。测试中的已审核标签为合成预置，非模型生成。
- `python3 -m unittest discover -s tests -p 'test_edit_pair_runtime.py' -v`：1/1，17.175 s。真实 CLI 与 stdio MCP 交换审核与导出，检查独立图像对、差分框和重复登记；此测试不代表实际语义、OCR 或模型质量。
- #116 `68469dacd21ede7a99c8488f32c970b8082d44db`，代码树 `74607f2ec8b55dc23c4e962f11901735491e7285`。相同源码树构建的跨卷测试二进制 SHA-256 `7c9814701f6c12289e847f6977d06c6de05a4dcaf687b0ef128bc1556e6ceb1a`。使用全新的 HOME、源和目标临时目录，重新执行 `dataset_intake_volumes --ignored --nocapture --test-threads=1`：4/4，1.58 s。Linux dev 39 → 27，四次探针均为 EXDEV，覆盖不同说明保留、重新打开、来源变化和双事务提交前保留来源。复现配置见同目录 A08 说明或 `crates/infrastructure/tests/dataset_intake_volumes.rs`。

## 不予放行的项目

1. P0 存储：另用真实旧导入命令导入一张 6000×4000 的合成 RGB PNG，受管 original 仍为 6000×4000、79,883 字节、SHA-256 `57c8232ebac94457c351822a169918ba2c663e0e6736a16decabe888c7c99857`，源文件未动。这证明旧命令的保留行为，**不证明**另有训练母版已按 4,194,304 像素预算输出。A03 仍需提供明确入口及母版尺寸、色彩、方向、透明度、原件/母版不同身份与失败恢复的验收样本。
2. #113 `2c1b96a5` 替换路径增加已存工作 SHA 验证，并非普通查看原图。#114 `54f79b69` 的草稿离开确认，与 #113 的恢复路径是不同改动；必须基于真正集成后的新 SHA 验证恢复不会丢未保存的同图草稿。未认证真实图源、Windows 或断电。
3. A02/A05/A06 仍需实测：裁剪后中英文 BBox Caption 与日文 OCR 原文逐字保存并随当前画面转换、无图像重复的语言采样/Full Train、多人角色与变体及私人标签经实际导出后的训练数据。不同集合的四套单语言 Caption 不能替代同一记录多语言标注证据。包内测试图只有合成内容，不代表真实图像质量。
4. Linux 跨卷不是 Windows 跨卷；无权以此批准 Windows 移动托管、全套 P0 或合并 main。
