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
        post_id = 7405457
        params = urlencode({"page": "dapi", "s": "post", "q": "index",
                            "json": 1, "id": post_id, "limit": 1})
        response = json.loads(get("https://safebooru.org/index.php?" + params, 1024 * 1024))
        rows = response.get("post") if isinstance(response, dict) else response
        if not isinstance(rows, list) or len(rows) != 1 or not isinstance(rows[0], dict):
            raise ValueError("expected one fixed test post")
        post = rows[0]
        url = urlsplit(post.get("file_url") or "")
        if (int(post["id"]) != post_id or post.get("rating") != "general"
                or min(int(post["width"]), int(post["height"])) < 800
                or url.scheme != "https" or url.username or url.password or url.port
                or not url.hostname
                or not (url.hostname == "safebooru.org" or url.hostname.endswith(".safebooru.org"))
                or not url.path.lower().endswith((".jpg", ".jpeg"))):
            raise ValueError("fixed test post no longer matches the General JPEG fixture")
        data = get(url.geturl(), 6 * 1024 * 1024)
        if not data.startswith(b"\xff\xd8"):
            raise ValueError("unexpected image format")
        path = directory / "fixture.jpg"
        path.write_bytes(data)
        print(f"Staged one General safebooru.org image, post {post_id}.", file=sys.stderr)
        print(path)
        return 0
    except (URLError, OSError, ValueError, TypeError, KeyError) as error:
        status = getattr(error, "code", None)
        info = f"HTTP {status}" if status else type(error).__name__
        print(f"LIVE SAFEBOORU NOT RUN: public test image unavailable ({info}).", file=sys.stderr)
        return 77


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
