import argparse
import csv
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from openpyxl import Workbook, load_workbook

import check_danbooru as check


def post(pid, ext="jpg", duration=None, tag="", artist="alice", deleted=False):
    return {"id": pid, "file_ext": ext, "is_deleted": deleted,
            "tag_string": tag, "tag_string_artist": artist,
            "media_asset": {"duration": duration}}


class StaticCountTests(unittest.TestCase):
    def test_media(self):
        for ext in ("jpg", "png", "webp", "avif", "gif"):
            self.assertTrue(check.is_still(post(1, ext)))
        for p in (post(1, "mp4"), post(1, "webm"), post(1, "zip"),
                  post(1, "gif", 1.2), post(1, "webp", 0), post(1, "png", 2),
                  post(1, "avif", tag="other_tag animated"), post(1, deleted=True)):
            self.assertFalse(check.is_still(p))
        p = post(1, "gif")
        del p["media_asset"]["duration"]
        with self.assertRaises(check.ScanError):
            check.is_still(p)

    def test_pagination_and_alias(self):
        api = Mock()
        api.posts.side_effect = [[post(5, artist="alice"), post(4, "gif", 3)],
                                 [post(3, "gif")]]
        api.alias.return_value = "alice"
        with patch.object(check, "PAGE_SIZE", 2):
            self.assertEqual(check.fetch_count(api, "old_alice"), (2, "已核验"))
        api.alias.assert_called_once_with("old_alice")
        self.assertEqual(api.posts.call_args_list[-1].args, ("old_alice", 4))

    def test_stalled_pagination_is_not_a_count(self):
        api = Mock()
        api.posts.side_effect = [[post(2)], [post(2)]]
        with patch.object(check, "PAGE_SIZE", 1), self.assertRaises(check.ScanError):
            check.fetch_count(api, "alice")

    def test_invalid_and_unknown_are_not_zero(self):
        api = Mock()
        self.assertIsNone(check.fetch_count(api, "-unsafe")[0])
        api.posts.assert_not_called()
        api.posts.return_value = []
        self.assertIsNone(check.fetch_count(api, "unknown")[0])

    def test_api_request_contract(self):
        api = check.Danbooru(0.1, 60)
        self.assertGreaterEqual(api.interval, 1.05)
        with patch.object(api, "get", return_value=[]) as get:
            api.posts("alice", 42)
            path, params = get.call_args.args
            self.assertEqual(path, "/posts.json")
            self.assertEqual(params["page"], "b42")
            self.assertIn("media_asset[duration]", params["only"])

    def test_real_workbook_outputs_from_mock_api(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            source, output = folder / "in.xlsx", folder / "out.xlsx"
            book = Workbook()
            sheet = book.active
            sheet.title = "画师总表"
            sheet.append(["序号", "画师标签", "画师名"])
            for n, tag in enumerate(("alice", "bob", "unknown", "error", "later"), 1):
                sheet.append([n, "artist:" + tag, "display " + tag])
            book.save(source)

            def posts(tag, before):
                self.assertIsNone(before)
                if tag == "error":
                    raise check.ScanError("模拟限流")
                if tag == "unknown":
                    return []
                count = {"alice": 20, "bob": 21}[tag]
                return [post(100, "mp4", artist=tag), post(99, "gif", 1, artist=tag),
                        *[post(i, artist=tag) for i in range(count, 0, -1)]]

            args = argparse.Namespace(input=source, output=output, start_row=2, limit=0)
            with self.assertRaisesRegex(check.ScanError, "start_row=5"):
                check.run(args, Mock(posts=posts))
            with output.with_suffix(".csv").open(encoding="utf-8-sig") as f:
                rows = list(csv.DictReader(f))
            self.assertEqual([r["Danbooru 静态帖数"] for r in rows], ["20", "21", "", "", ""])
            self.assertEqual(rows[4]["静态帖核验结果"], "待核验")
            book = load_workbook(output)
            self.assertEqual(list(book["大于20张"].values)[1:], [(2, "artist:bob", "display bob", 21)])
            book.close()


if __name__ == "__main__":
    unittest.main()
