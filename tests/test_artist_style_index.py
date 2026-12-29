"""Use local fixtures only. The opt-in model test never contacts a provider."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "apps/desktop/src/artist_style"))
sys.path.insert(0, str(ROOT / "scripts"))
import artist_style as style
import timeline


class StyleIndexTest(unittest.TestCase):
    def setUp(self):
        self.home = tempfile.TemporaryDirectory()
        self.addCleanup(self.home.cleanup)
        self.catalog = Path(self.home.name)/"gallery.sqlite3"
        self.source = sqlite3.connect(self.catalog)
        self.addCleanup(self.source.close)
        self.source.executescript("""
            CREATE TABLE media(id INTEGER PRIMARY KEY, keep INTEGER, metadata TEXT);
            CREATE TABLE collections(id INTEGER PRIMARY KEY, provider TEXT, tag TEXT, category INTEGER);
            CREATE TABLE collection_media(collection_id INTEGER, media_id INTEGER);
            CREATE TABLE agent_reviews(media_id INTEGER, image_sha256 TEXT,decision TEXT);
            INSERT INTO collections VALUES(1,'danbooru','demo',1),(2,'gelbooru','demo',1);
        """)
        self.root = ROOT / "docs/overview/images"
        for i in range(1,5):
            self.put(i, None if i%3==0 else 2024)
        self.source.execute("INSERT INTO collection_media VALUES (2,1)")
        self.source.commit()
        self.db = timeline.open_index(self.catalog.with_suffix(".artist-index"))
        self.addCleanup(self.db.close)

    def put(self, i, year, keep=1):
        file = sorted(self.root.glob("*.png"))[i-1]
        obj = {"sha256":style.digest(file),"path":str(file),
               "post":{"created_at":f"{year}-11-01" if year else None}}
        self.source.execute("INSERT INTO media VALUES(?,?,?)", (i,keep,json.dumps(obj)))
        self.source.execute("INSERT INTO collection_media VALUES (?,?)", (1+i%2,i))
        self.source.commit()

    def test_only_final_kept_members_without_duplicate_booru_rows(self):
        items=timeline.rows(self.source,"booru:demo")
        self.assertEqual([row[0] for row in items],[1,2,3,4])
        self.assertIsNone(items[2][3])
        self.put(5,2025,0)
        self.assertEqual(timeline.rows(self.source,"booru:demo"),[])
        self.source.execute("""INSERT INTO agent_reviews SELECT 5,json_extract(metadata,'$.sha256'),'reject'
                               FROM media WHERE id=5""")
        self.assertEqual(timeline.rows(self.source,"booru:demo"),items)

    def test_cache_unknown_year_manual_override_and_new_images(self):
        import numpy as np
        work=[]
        class Model:
            def vector(self, image):
                work.append(image.size)
                return style.StyleFeatures(np.array([1.,0.]),None,np.ones(4))
        def run():
            return timeline.analyze(self.source,self.db,"booru:demo",self.root,"synthetic",style,Model)
        self.assertEqual(run()["extracted"],4)
        self.assertEqual(run()["state"],"cached")
        self.assertEqual(len(work),4)
        def group():
            return json.loads(self.db.execute("SELECT report FROM timelines").fetchone()[0])["groups"][0]
        self.assertEqual(group()["year"],2024)
        self.db.execute("INSERT INTO corrections VALUES(?,?,?)",("booru:demo",group()["members"][0][1],2021))
        self.db.commit()
        self.put(5,None)
        self.assertEqual(run()["extracted"],1)
        self.assertEqual(group()["year"],2021)
        self.assertEqual(len(group()["members"]),5)
        self.assertTrue(group()["manual"])
        self.db.execute("DELETE FROM corrections")
        self.db.commit()
        self.source.execute("UPDATE media SET metadata=json_set(metadata,'$.post.created_at',null)")
        self.source.commit()
        self.assertEqual(run()["extracted"],0)
        self.assertIsNone(group()["year"])

    @unittest.skipUnless(os.environ.get("BDM_OFFLINE_STYLE_FIXTURE")=="1","local model not required")
    def test_shipped_model_process_and_cached_reopen(self):
        args={"catalog":str(self.catalog),"root":str(self.root),"artist":"booru:demo","minimum":3,
              "style":(ROOT/"scripts/artist_style.py").read_text(encoding="utf8"),
              "preflight":(ROOT/"scripts/artist_dataset_preflight.py").read_text(encoding="utf8")}
        def run():
            process=subprocess.run([sys.executable,"-I","-B","-c",Path(timeline.__file__).read_text(encoding="utf8")],
                input=json.dumps(args).encode(),capture_output=True,timeout=180,
                env=dict(os.environ,HF_HUB_OFFLINE="1",TRANSFORMERS_OFFLINE="1"))
            if process.returncode:
                self.fail(process.stderr.decode(errors="replace")[-900:])
            response=json.loads(process.stdout)
            self.assertIn(response["state"],("cached","complete"))
            return response["extracted"]
        self.assertEqual(run(),4)
        self.assertEqual(run(),0)
        self.put(5,2026)
        self.assertEqual(run(),1)
