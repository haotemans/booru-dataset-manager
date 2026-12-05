# Danbooru artist post-count check

This workflow checks every artist name in the supplied workbook against the exact Danbooru `artist` tag and reads its `post_count`.

## Input

Upload the workbook to:

`tools/danbooru_artist_count/input/画师总表_NAI5(1).xlsx`

The workflow starts automatically when that file is pushed. You can also start it manually from **Actions → Danbooru artist count check → Run workflow**. Enter `0` for all rows; a positive number checks only the first N names.

## Results

Download the run's `danbooru-artist-count-results` artifact. It contains an Excel workbook and CSV. The workbook adds count, verification status and UTC check time to the original artist sheet, and creates a separate `大于20张` sheet.

- `post_count > 20`: 大于20
- `post_count <= 20`: 20张及以下
- Missing tags and request failures are marked separately and are not counted as passing.

The workflow runs at a conservative request pace and may take several hours for a large list. If the Danbooru API credentials are available, add repository Actions secrets named `DANBOORU_LOGIN` and `DANBOORU_API_KEY`. Never commit credentials.
