import os, re, csv, time, argparse
from datetime import datetime, timezone
from pathlib import Path

import requests
from openpyxl import load_workbook
from openpyxl.styles import Font, PatternFill

BASE = "https://danbooru.donmai.us/tags.json"
ARTIST_CATEGORY = 1


def clean_tag(value):
    value = str(value or "").strip()
    if value.lower().startswith("artist:"):
        value = value.split(":", 1)[1]
    return value.strip()


def fetch_count(session, name, retries=5):
    pattern = "^" + re.escape(name) + "$"
    params = {
        "search[name_matches]": pattern,
        "search[category]": ARTIST_CATEGORY,
        "limit": 2,
    }
    for attempt in range(retries):
        try:
            response = session.get(BASE, params=params, timeout=30)
            if response.status_code == 429 or response.status_code >= 500:
                time.sleep(min(60, 2 ** attempt * 2))
                continue
            response.raise_for_status()
            data = response.json()
            exact = [
                item for item in data
                if str(item.get("name", "")).casefold() == name.casefold()
                and item.get("category") == ARTIST_CATEGORY
            ]
            if not exact:
                return None, "未找到 artist 标签"
            return int(exact[0].get("post_count", 0)), "已核验"
        except (requests.RequestException, ValueError, KeyError) as exc:
            if attempt == retries - 1:
                return None, "请求失败: " + str(exc)[:160]
            time.sleep(min(60, 2 ** attempt * 2))
    return None, "请求重试耗尽"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--delay", type=float, default=0.5)
    parser.add_argument("--limit", type=int, default=0, help="仅测试前N位；0表示全量")
    args = parser.parse_args()

    source = Path(args.input)
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)

    workbook = load_workbook(source)
    if "画师总表" not in workbook.sheetnames:
        raise RuntimeError("找不到工作表：画师总表")
    sheet = workbook["画师总表"]
    headers = {str(cell.value).strip(): cell.column for cell in sheet[1] if cell.value is not None}
    name_col = headers.get("画师名")
    if not name_col:
        raise RuntimeError("找不到“画师名”列")

    new_headers = ["Danbooru作品数", "Danbooru核验结果", "核验时间(UTC)"]
    start_col = sheet.max_column + 1
    for offset, header in enumerate(new_headers):
        cell = sheet.cell(1, start_col + offset, header)
        cell.font = Font(bold=True, color="FFFFFF")
        cell.fill = PatternFill("solid", fgColor="4472C4")

    session = requests.Session()
    session.headers.update({
        "User-Agent": "DanbooruArtistCountChecker/1.0 (GitHub Actions; contact repository owner)"
    })
    login = os.getenv("DANBOORU_LOGIN", "").strip()
    api_key = os.getenv("DANBOORU_API_KEY", "").strip()
    if login and api_key:
        session.auth = (login, api_key)

    rows = [
        row for row in range(2, sheet.max_row + 1)
        if clean_tag(sheet.cell(row, name_col).value)
    ]
    if args.limit > 0:
        rows = rows[:args.limit]

    checked_at = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S")
    csv_path = output.with_suffix(".csv")
    with csv_path.open("w", newline="", encoding="utf-8-sig") as csv_file:
        writer = csv.writer(csv_file)
        writer.writerow(["画师名", "Danbooru作品数", "Danbooru核验结果"])
        total = len(rows)
        for index, row in enumerate(rows, 1):
            original = sheet.cell(row, name_col).value
            name = clean_tag(original)
            count, status = fetch_count(session, name)
            result = (
                "大于20" if count is not None and count > 20
                else "20张及以下" if count is not None
                else status
            )
            sheet.cell(row, start_col, count)
            sheet.cell(row, start_col + 1, result)
            sheet.cell(row, start_col + 2, checked_at)
            writer.writerow([original, count if count is not None else "", result])

            if index % 50 == 0 or index == total:
                print(f"进度: {index}/{total}", flush=True)
                workbook.save(output)
                csv_file.flush()
            time.sleep(max(0, args.delay))

    if "大于20张" in workbook.sheetnames:
        del workbook["大于20张"]
    qualified = workbook.create_sheet("大于20张")
    qualified.append(["序号", "画师标签", "画师名", "Danbooru作品数"])
    for row in rows:
        count = sheet.cell(row, start_col).value
        if isinstance(count, int) and count > 20:
            qualified.append([
                sheet.cell(row, headers.get("序号", 1)).value,
                sheet.cell(row, headers.get("画师标签", name_col)).value,
                sheet.cell(row, name_col).value,
                count,
            ])
    qualified.freeze_panes = "A2"
    qualified.auto_filter.ref = qualified.dimensions
    for column, width in {"A": 10, "B": 36, "C": 30, "D": 18}.items():
        qualified.column_dimensions[column].width = width

    workbook.save(output)
    print(f"完成：{len(rows)} 位画师；Excel={output}；CSV={csv_path}", flush=True)


if __name__ == "__main__":
    main()
