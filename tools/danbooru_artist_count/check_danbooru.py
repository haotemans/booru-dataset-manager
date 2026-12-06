"""Count visible static Danbooru posts without downloading any media."""
import argparse
import base64
import csv
import json
import os
import re
import time
from datetime import datetime, timezone
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener

from openpyxl import load_workbook
from openpyxl.styles import Font, PatternFill

BASE = "https://danbooru.donmai.us"
ROOT = "https://github.com/haotemans/booru-dataset-manager"
PAGE_SIZE = 100
STILL_TYPES = {"jpg", "jpeg", "png", "gif", "webp", "avif"}
MOTION_TAGS = {"animated", "video", "ugoira", "animated_gif", "animated_png", "animated_webp", "animated_avif"}
QUALIFIED = "大于20"


class ScanError(Exception):
    """Stop safely and leave unverified rows out of the qualifying list."""


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def clean_tag(value):
    value = re.sub(r"^artist:\s*", "", str(value or "").strip(), flags=re.I)
    return re.sub(r"\s+", "_", value).lower()


def valid_tag(value):
    return bool(value and value[0] not in "-+~/" and not re.search(r'[:*?~"\\\x00-\x1f\x7f]', value))


def is_still(post):
    ext, deleted = post.get("file_ext"), post.get("is_deleted")
    if not isinstance(ext, str) or type(deleted) is not bool:
        raise ScanError("接口缺少文件类型或删除状态")
    if deleted or ext.lower() not in STILL_TYPES:
        return False
    tags = post.get("tag_string")
    if not isinstance(tags, str):
        raise ScanError("接口缺少帖子标签")
    if MOTION_TAGS.intersection(tags.split()):
        return False
    asset = post.get("media_asset")
    if not isinstance(asset, dict) or "duration" not in asset:
        raise ScanError("接口缺少媒体时长，不能确认是否静态")
    return asset["duration"] is None


class Danbooru:
    def __init__(self, delay, max_seconds):
        self.opener = build_opener(NoRedirect())
        self.interval = max(1.05, delay)
        self.next_request = 0
        self.deadline = time.monotonic() + max_seconds
        user_id = os.getenv("DANBOORU_USER_ID", "").strip()
        agent = f"BooruDatasetManagerArtistCheck/2.0 (+{ROOT})"
        if user_id.isdecimal():
            agent += f" (user #{user_id})"
        self.headers = {"Accept": "application/json", "User-Agent": agent}
        login = os.getenv("DANBOORU_LOGIN", "").strip()
        key = os.getenv("DANBOORU_API_KEY", "").strip()
        if bool(login) != bool(key):
            raise ScanError("须同时配置 Danbooru 用户名和 API Key")
        if login:
            token = base64.b64encode(f"{login}:{key}".encode()).decode("ascii")
            self.headers["Authorization"] = "Basic " + token

    def get(self, path, params):
        if path not in ("/posts.json", "/tag_aliases.json"):
            raise ScanError("不支持的查询路径")
        now = time.monotonic()
        due = max(self.next_request, now)
        if due >= self.deadline:
            raise ScanError("已达到本次运行时限")
        time.sleep(due - now)
        self.next_request = time.monotonic() + self.interval
        request = Request(BASE + path + "?" + urlencode(params), headers=self.headers)
        try:
            with self.opener.open(request, timeout=25) as response:
                rows = json.load(response)
        except HTTPError as exc:
            raise ScanError(f"Danbooru HTTP {exc.code}，不再发送后续请求") from None
        except (OSError, ValueError):
            raise ScanError("Danbooru 网络异常或返回无效 JSON") from None
        if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
            raise ScanError("Danbooru 返回的列表格式异常")
        return rows

    def posts(self, tag, before):
        params = {
            "tags": tag,
            "limit": PAGE_SIZE,
            "only": "id,file_ext,is_deleted,tag_string,tag_string_artist,media_asset[duration]",
        }
        if before is not None:
            params["page"] = f"b{before}"
        return self.get("/posts.json", params)

    def alias(self, tag):
        rows = self.get("/tag_aliases.json", {
            "search[antecedent_name_matches]": tag,
            "search[status]": "active",
            "search[category]": 1,
        })
        matches = {r["consequent_name"] for r in rows
                   if r.get("status") == "active" and r.get("antecedent_name") == tag
                   and isinstance(r.get("consequent_name"), str) and valid_tag(r["consequent_name"])}
        if len(matches) > 1:
            raise ScanError("接口返回冲突的画师别名")
        return next(iter(matches), None)


def fetch_count(client, name):
    if not valid_tag(name):
        return None, "画师标签格式待核对"
    before = None
    count = 0
    canonical = name
    while True:
        posts = client.posts(name, before)
        if not posts:
            return (None, "未查到该标签的可见帖子") if before is None else (count, "已核验")
        ids = [post.get("id") for post in posts]
        if (len(posts) > PAGE_SIZE
                or any(type(pid) is not int or pid <= 0 for pid in ids)
                or any(a <= b for a, b in zip(ids, ids[1:]))
                or (before is not None and ids[0] >= before)):
            raise ScanError("帖子分页未按 ID 向后推进")
        tags = [post.get("tag_string_artist") for post in posts]
        if not all(isinstance(item, str) for item in tags):
            raise ScanError("接口缺少画师标签")
        artists = [item.split() for item in tags]
        if before is None and not any(name in item for item in artists):
            canonical = client.alias(name)
            if not canonical or not any(canonical in item for item in artists):
                return None, "未核实为 Danbooru 画师标签"
        if not all(canonical in item for item in artists):
            raise ScanError("检索结果与画师标签不一致")
        count += sum(is_still(post) for post in posts)
        if len(posts) < PAGE_SIZE:
            return count, "已核验"
        before = ids[-1]


def csv_safe(value):
    if isinstance(value, str) and value.lstrip().startswith(("=", "+", "-", "@")):
        return "'" + value
    return value


def run(args, client):
    source, output = Path(args.input), Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    workbook = load_workbook(source)
    if "画师总表" not in workbook.sheetnames:
        raise ScanError("找不到「画师总表」")
    sheet = workbook["画师总表"]
    headers = {str(cell.value).strip(): cell.column for cell in sheet[1] if cell.value is not None}
    tag_col = headers.get("画师标签") or headers.get("画师名")
    if not tag_col:
        raise ScanError("找不到「画师标签」或「画师名」")
    seq_col, name_col = headers.get("序号", 1), headers.get("画师名", tag_col)
    count_col = sheet.max_column + 1
    titles = ("Danbooru 静态帖数", "静态帖核验结果", "核验时间 UTC")
    for i, title in enumerate(titles):
        cell = sheet.cell(1, count_col + i, title)
        cell.font = Font(bold=True, color="FFFFFF")
        cell.fill = PatternFill("solid", fgColor="4472C4")

    # Mark all input rows, even if this run is a sample or stops early.
    rows = [row for row in range(2, sheet.max_row + 1)
            if str(sheet.cell(row, tag_col).value or "").strip()]
    for row in rows:
        sheet.cell(row, count_col + 1, "待核验")
    todo = [row for row in rows if row >= args.start_row]
    if args.limit:
        todo = todo[:args.limit]

    if "大于20张" in workbook.sheetnames:
        del workbook["大于20张"]
    qualified = workbook.create_sheet("大于20张")
    qualified.append(["序号", "画师标签", "画师名", titles[0]])
    qualified.freeze_panes = "A2"
    for col, width in {"A": 10, "B": 36, "C": 30, "D": 22}.items():
        qualified.column_dimensions[col].width = width

    cache, error = {}, None
    for index, row in enumerate(todo, 1):
        name = clean_tag(sheet.cell(row, tag_col).value)
        try:
            if name not in cache:
                cache[name] = fetch_count(client, name)
            count, status = cache[name]
        except ScanError as exc:
            error = f"第 {row} 行暂停：{exc}。可用 start_row={row} 从该行继续。"
            sheet.cell(row, count_col + 1, "查询中断，待核验")
            break
        if count is not None:
            status = QUALIFIED if count > 20 else "20张及以下"
            sheet.cell(row, count_col, count)
        sheet.cell(row, count_col + 1, status)
        sheet.cell(row, count_col + 2, datetime.now(timezone.utc).isoformat(timespec="seconds"))
        if status == QUALIFIED:
            values = [sheet.cell(row, col).value for col in (seq_col, tag_col, name_col)]
            qualified.append([*values, count])
            for cell in qualified[qualified.max_row]:
                if isinstance(cell.value, str):
                    cell.data_type = "s"
        if index % 100 == 0:
            print(f"已处理 {index}/{len(todo)} 行；Excel 第 {row} 行", flush=True)

    qualified.auto_filter.ref = qualified.dimensions
    workbook.save(output)
    with output.with_suffix(".csv").open("w", newline="", encoding="utf-8-sig") as f:
        writer = csv.writer(f)
        writer.writerow(["Excel 行号", "画师标签", "画师名", *titles])
        for row in rows:
            writer.writerow([row, *[csv_safe(sheet.cell(row, col).value)
                                   for col in (tag_col, name_col, count_col, count_col + 1, count_col + 2)]])
    print(f"本批符合静态帖 >20 的行数：{qualified.max_row - 1}。", flush=True)
    if error:
        raise ScanError(error)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--delay", type=float, default=1.05)
    parser.add_argument("--start-row", type=int, default=2, help="从 Excel 的哪个实际行号开始")
    parser.add_argument("--limit", type=int, default=0, help="最多检查几行；0 表示不限定行数")
    parser.add_argument("--max-seconds", type=int, default=18000)
    args = parser.parse_args()
    if args.start_row < 2 or args.limit < 0 or args.max_seconds < 1:
        parser.error("start-row 必须至少为 2，limit 须非负，max-seconds 须为正数")
    try:
        run(args, Danbooru(args.delay, args.max_seconds))
    except ScanError as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
