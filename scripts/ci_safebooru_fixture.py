"""Fetch at most one small, general-rated Safebooru image for an opt-in CI smoke."""
import json
from pathlib import Path
import sys
from urllib.error import URLError
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def get(url, limit):
    request = Request(url, headers={"User-Agent": "BDM-CI (single test image; GitHub: haotemans/booru-dataset-manager)"})
    with build_opener(NoRedirect).open(request, timeout=15) as response:
        data = response.read(limit + 1)
    if len(data) > limit:
        raise ValueError("response exceeds smoke limit")
    return data


def main(directory):
    try:
        params = urlencode({"tags": "landscape rating:g", "limit": 16})
        rows = json.loads(get("https://safebooru.donmai.us/posts.json?" + params, 1024 * 1024))
        if not isinstance(rows, list):
            raise ValueError("unexpected listing response")
        for post in rows:
            url = urlsplit(post.get("file_url") or "")
            ext = post.get("file_ext")
            if (post.get("rating") != "g" or post.get("is_deleted")
                    or ext not in {"jpg", "png"} or url.scheme != "https"
                    or url.netloc != "cdn.donmai.us"
                    or min(post["image_width"], post["image_height"]) < 800
                    or not 0 < post["file_size"] <= 6 * 1024 * 1024):
                continue
            data = get(url.geturl(), 6 * 1024 * 1024)
            if not data.startswith(b"\x89PNG\r\n\x1a\n" if ext == "png" else b"\xff\xd8"):
                raise ValueError("unexpected image format")
            path = directory / ("fixture." + ext)
            path.write_bytes(data)
            print(f"Staged one General Safebooru image, post {int(post['id'])}.", file=sys.stderr)
            print(path)
            return 0
        raise ValueError("no eligible General static image")
    except (URLError, OSError, ValueError, TypeError, KeyError) as error:
        status = getattr(error, "code", None)
        info = f"HTTP {status}" if status else type(error).__name__
        print(f"LIVE SAFEBOORU NOT RUN: public test image unavailable ({info}).", file=sys.stderr)
        return 77


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
