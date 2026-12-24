# Artist datasets

## 画风聚类

### 在画师图库直接预览

进入 **画师 → 单个 Danbooru 画师 → 画风聚类**，默认勾选 **按画师自动选阈值**，设置最少张数后
点击 **开始分析**。范围为该画师所有本地保留、单画师署名的 General 作品，
不受当前分页或搜索框影响。查询合集和角色页没有此入口。使用下方的 Kaloscope
环境，桌面程序和同一版本的 `bdm.exe`、`scripts` 需要放在一起。

默认只读本地数据。旧图库缺上传日期时可勾选 **联网补查上传年份**，按画师标签
向 Danbooru 查询最近至多 2000 条 General 元数据，在本机匹配帖子 ID。
程序不会上传图片、写回日期或改动图库。未匹配作品不参与分组。

完成后点 **打开交互报告**，也可在程序数据目录下的
`artist-style/<时间戳>/timeline.html` 打开。请保留旁边的 `examples` 和
`styles.json`。报告包含本地作品缩略图和编号，仅在本机使用。
拖动阈值可直接重新分组，点 **看全组** 展开全部作品，点缩略图后用方向键切换。
默认每组至少 3 张。取消自动选阈值即可手动设置最低相似度。报告中的调整仅影响预览，
不会重新搜索自动阈值。点击 **恢复分析参数** 可回到运行时的阈值与最少张数。
蓝框标出建议年份。悬停在年份格上可查看该次分组的原始得分，悬停在一致度上可查看投票阈值。

等价的只读图库分析命令如下。旧图库可按需追加 `--lookup-years` 或
`--preflight D:\exports\years.json`。

```powershell
.\bdm.exe artist-style --catalog D:\BDM\data\catalog.sqlite3 --library-root D:\BDM\data\library --artist rella --min-samples 3 --output D:\exports\rella-review --allow-writes
```

### 生成训练标签

在 BDM 选择**平铺导出**和**标签**，将待分析的多年作品放在同一次导出中。保留
`annotations.jsonl`、`.bdm-manifests` 和图文对。画师白名单沿用预检的
`{"verified_artist_tags":["rella","ask_(askzy)"]}` 格式，使用原始 Danbooru 标签。
仓库的 `datasets/artists/pilot_artists.json` 仅供试用。Windows 包自带脚本，
需要另备白名单、Python 环境、Kaloscope 代码和模型。

### 本地运行

以下 PowerShell 示例在解压的 Windows 包目录执行。省略 `--min-similarity` 时按画师自动选择。
追加 `--min-similarity 0.40` 可指定固定阈值，仍使用多阈值年份投票。
阈值越高，组内越相似，也越容易把连续画风分成小组。

```powershell
$options = @(
  '--export', 'D:\exports\artist-tags',
  '--artists', 'D:\lists\artists.json',
  '--min-samples', '3', '--allow-writes'
)
.\bdm.exe artist-style @options --output D:\exports\style-review
Start-Process D:\exports\style-review\timeline.html
# 检查代表作和年份分布后，用选定的参数在另一个新目录生成训练副本。
.\bdm.exe artist-style @options --output D:\exports\style-final --write-training
```

- `timeline.html` 按画师和阶段展示最多三张代表作、逐年数量和组内文件名。
  `styles.json` 记录每图上传年及来源、帖子 ID、图文摘要、建议标签、跳过原因、
  模型摘要和参数。传入 `--write-training` 才会在 `train/` 写入图片副本和同名 TXT。
  每次运行都重新提取特征和分组。输出必须是导出目录之外的新目录。
- 只处理单一白名单画师、General、符合预检尺寸和格式要求的 2020–2026 年上传作品。
  跳过 Caption、多人署名和日期不明的项目。索引、图片或标签校验失败时终止。
  聚类过程不联网，不改 SQLite、原始文本、审核结果或分辨率桶。
- 默认模型的余弦相似度由全图特征（76%）、局部纹理（18%）和多尺度明暗与色彩过渡
  （6%）构成。一次推理中取 DINOv3 ViT-B/16 第 3、6 层图块特征的均值和标准差，
  排除分类和存储令牌。另在统一尺度下统计间隔 1、4、12 像素的亮度、色度差分及亮度
  二阶差分，用于描述边缘、细线和渐变。局部特征以画师均值为中心，按全图特征到画师
  主方向的夹角调整尺度。其他模型缺少对应层或某项特征没有变化时，权重回归全图特征。
- 每位画师单独计算两项校正力度。第一项用角色和系列，第二项用部分人物、场景和
  道具标签。至少两张带标签且至少两张不带才纳入，完全相同的标签分布只计一次。
  针对每张图，比较其标签在至多 5 个视觉近邻和其余全体作品中的出现率，排除自身，
  并列近邻按比例计入。平均超出越多、可比作品越多、波动越小，校正力度越大，
  上限 65%。没有证据则该项为零。用岭回归联合估计各项偏差，题材输入权重减半，
  分别扣除对应比例后重新归一化。色彩、光照和媒介标签不参与回归。
  报告及 `styles.json` 的 `adjustments` 记录各画师的实际权重、校正比例和可比张数。
  校正比例不代表准确率。标签不全、画风和题材一起变化时仍需目视复核。
- 用校正后的特征进行余弦距离完全链接层次聚类，
  避免仅靠一张过渡图把两种画风串起来。代表作按组内平均余弦相似度排序。
  每位画师的距离计算占用随作品数平方增长，建议先用小样本调参。
- 自动模式在同一棵聚类树上以 0.01 为步长，考察 0.02 到 0.98 中至少有两个合格组的阈值。
  对每张入组作品，将其所在组与相邻四个阈值（±0.01、±0.02）下所在组比较，取成员交并比，
  未入组记零。取平均得到稳定度。总分为（75% 稳定度 + 25% 分组多样性）乘以当前入组率
  和附近最低入组率的均值。多样性为 1 减去各组在入组作品中的占比平方和。分数相同时优先
  靠近 0.40，仍并列选较高值。没有可比较的分法则回退到 0.40。选阈值不读取年份。
  `styles.json` 的 `adjustments[画师].selection` 记录实际阈值、选择方式和投票范围。
- 年份只在分组完成后参与命名。各次分组先按 **组内该年张数 ÷（该画师当年全部入选张数 + 4）**
  评分，分母包含待复核作品。加 4 用于降低小样本的影响。比如一组覆盖 2021 年的
  3/4 张和 2024 年的 8/36 张，得分分别为 0.375 和 0.20，建议 `year2021`。
  只比较组内至少两张的年份，同分先选组内张数多的，再取较晚年份。若每年都仅一张，
  该次分组取较晚年份。
- 年份投票使用当前阈值和 ±0.02、±0.04 范围内的有效阈值。各次合格组按与当前组的
  共有张数乘以成员交并比投票。只选当前组内有支持的年份，优先至少两张的年份。同票优先
  当前分组原建议，再按平滑得分、张数和年份排序。成员稳定度为全部票重除以
  （当前组张数 × 有效阈值数），年份一致度用同一分母只统计获选年份。低于 60% 或仅有
  单张支持时建议复核；该提示不影响训练副本的导出资格。两项数值均不代表画风识别准确率。
  同年多组额外使用 `style2026_1`、
  `style2026_2` 等标签，按最小帖子 ID 排序，数据集改变时编号可能变化。
  训练副本中统一使用 `@画师, yearYYYY, …`，替换已有的阶段标签。默认不足三张
  的组仅列入复核。上传年和阶段标签都不能证明原作创作年。角色、构图或题材也
  可能影响相似度，模型不会自动确认风格或判断作品质量。

### 旧数据补年份

新下载的 Danbooru / Safebooru 作品保留 `source.created_at`。旧导出缺失时，
可用以下独立的联网预检按白名单分页查询元数据，每位画师最多取指定条数，
然后为上面的聚类命令追加 `--preflight D:\exports\years.json`。
只按相同画师和 Danbooru 帖子 ID 匹配。未覆盖的旧作品仍会跳过。

```powershell
python scripts/artist_dataset_preflight.py --artists D:\lists\artists.json --max-posts 2000 --output D:\exports\years.json
```

### 运行环境

Windows 默认从 `%LOCALAPPDATA%\BDM\artist-style` 读取以下三个目录。
可用 `BDM_ANALYSIS_PYTHON`、`--kaloscope`、`--model-dir` 分别覆盖。
源代码环境也可直接用对应 Python 运行 `scripts/artist_style.py`。

1. `runtime\Scripts\python.exe` 为独立 Python 3.12 环境。下述 DINOv3 配置需要
   CPU 版 torch、torchvision、safetensors、Pillow、NumPy 和 SciPy。
2. `kaloscope\` 使用 [Kaloscope 源码](https://github.com/Chenkin-x/comfyui-kaloscope/tree/1f1f12d4103fd10c6f890ecf197a0e280d1979d5)，包含 `model_loading.py`。
3. `model\` 使用 [Kaloscope 3.0 Preview v1](https://huggingface.co/heathcliff01/Kaloscope3.0-preview/tree/5e4bfa229619b7c459ec126283827373df9de564/v1-artist-classifier)
   的 `config.json` 和 `model.safetensors`，通过 `projector` 提取特征。
   权重 SHA-256 为 `3e6a971eecc8983047a6e27af8b954368b9ec4fd8bd493f958875210845ef0a1`。
   仅使用可信源码和模型。上游加载器可执行自定义预处理，部分非 safetensors
   权重使用 Python 反序列化。其他架构可能需要额外依赖和不同硬件，需单独验证。

## Read-only ModelScope preflight

This is a separate workflow from the existing Pixel Art pipeline. It currently
**does not download, caption, crop, or upload any media**.

## Destination and secrets

Target: `feiyun12/artist_datasets`. The workflow reads the optional
`MODELSCOPE_DATASET_ID2` repository secret and falls back to this explicitly
confirmed dataset ID when the secret is unavailable. `MODELSCOPE_TOKEN`
remains a mandatory GitHub repository secret.
Secrets must be configured in `haotemans/booru-dataset-manager`, not
another GitHub repository. The actual token value must never be committed.

Read-only integration verification on 2026-11-12 confirmed the configured token
could access the private dataset, whose existing files were only `README.md`
and `.gitattributes`. A pilot inspection of 180 Danbooru post records returned
151 metadata candidates; neither artwork creation dates nor aesthetic quality,
rights or visual descriptions were verified. See the diagnostic workflow artifact.

The ModelScope destination must be **private** for future third-party
media processing. Read-only preflight rejects a non-private destination.
Verify the repo type, path, visibility and file listing before proceeding.

## How to check

1. Open **Actions → Artist dataset preflight → Run workflow** on the default
   branch, after the feature PR has been merged.
2. Verify its test job and inspection job succeed.
3. Open the **artist-dataset-preflight-report** artifact. It contains only
   metadata and candidate dimensions; never secrets or image bytes.
4. Check the existing ModelScope file layout for collisions.

A pull request only runs offline unit tests. The explicit manual workflow is
the only path that contacts ModelScope and Danbooru.

## Wider production contract (partially implemented)

- Use the reviewed artist allowlist, rather than all found Artist Tags.
- Select artwork from 2020–2026, prioritizing recent works. Danbooru
  `created_at` is an *upload date* and not proof of an artwork's original year.
- Inspect 500 candidate images per analysis batch; scan 50 artists daily.
- Minimum short side 576px and 550,000 effective pixels; avoid any upscaling.
- Preserve high-resolution sources up to longest side 2048px; reduce larger
  images with quality resampling, protect the color profile, and retain source
  URLs and original hashes.
- Candidate ratio pool 11; normally 9 active, ceiling 13 if evidence warrants.
  Resolution and crop planning should preserve text, figures and composition,
  align stored dimensions to multiples of 32, and log decisions.
- Use source identity, exact hashes and reviewed perceptual similarity for
  duplicate removal.
- Style organization: **Artist Tag → year tag → style/lighting/material tags**;
  these groupings do not create new resolution buckets.
- Four files per accepted image: image, `ID.caption.txt`,
  `ID.tags.txt`, and immutable `ID.raw.txt`.
- Caption: coherent English description including artist, character,
  appearance, clothing, scene, composition, lighting, skin, brushwork,
  visible typography, overlays and accurately normalized 0–1000 BBoxes.
- Optimized Danbooru tags: `@artist`, character names and validated
  category tags, replace underscores with spaces, comma-separated.
- Raw TXT: unchanged original Danbooru post JSON, preserved for correction.
- Image captions require actual visual verification; tag translation alone
  is not an acceptable substitute.
- Media upload requires review of redistribution rights, content suitability,
  verified remote persistence and a resumable checkpoint. A private dataset
  does not by itself grant training or redistribution rights.

## Local offline checks

```sh
python -m unittest discover -s tests -p "test_artist*.py" -v
```

The separate preflight script requires internet access and credentials for
the optional ModelScope check. The pilot list in
`datasets/artists/pilot_artists.json` is a small sample, not the full
approved artist roster.
