"""Sampling/coordinate contract, runs without any ML dependency or network."""
import hashlib
import sys
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from bdm_train_cpu import checked_supplement, batches, pick, project


class ScopedTraining(unittest.TestCase):
    def setUp(self):
        self.row = {"id": 5, "image_sha256": "a"*64, "caption": "猫坐在窗台。"}
        self.bundle = {"dataset": {"id": 7, "expected_revision": 3}, "manifest_sha256": "b"*64,
                       "samples": [self.row]}
        self.entry = {"id": 5, "image_sha256": "a"*64, "source_language": "zh",
                      "caption_sha256": hashlib.sha256(self.row["caption"].encode()).hexdigest(),
                      "translation": "A cat sits on the sill."}
        self.spec = {**{k:self.bundle[k] for k in ("dataset", "manifest_sha256")},
                     "schema":"bdm-language-supplement-v1","members":[self.entry]}

    def test_seed_ratio_boundaries_missing_fallback_and_no_cross_set(self):
        ent = checked_supplement(self.bundle, self.spec)[5]
        def choice(seed,bps,fallback="error"):
            return pick(self.row,ent,seed,0,bps,fallback)
        self.assertEqual(choice(0,0),("A cat sits on the sill.","en",False))
        self.assertEqual(choice(0,10000),("猫坐在窗台。","zh",False))
        first = [choice(i,3500) for i in range(2000)]
        self.assertEqual(first,[choice(i,3500) for i in range(2000)])
        self.assertTrue(620 < sum(v[1]=="zh" for v in first) < 780)
        del ent["translation"]
        with self.assertRaises(ValueError): choice(0,0)
        self.assertEqual(choice(0,0,"source"),("猫坐在窗台。","zh",True))
        for key,wrong in [("dataset",{"id":8,"expected_revision":3}),
                          ("manifest_sha256","c"*64),("members",[]),
                          ("members",[dict(ent,caption_sha256="0"*64)]),
                          ("members",[ent,ent])]:
            with self.subTest(key=key),self.assertRaises(ValueError):
                checked_supplement(self.bundle,dict(self.spec,**{key:wrong}))

    def test_resize_center_crop_half_open_boxes_and_clipped_ocr(self):
        plan={"resized":[1600,810],"offset":[0,5],"output":[1600,800]}
        self.assertEqual(project([100,100,250,500],plan,(32,16)),[3,1,8,8])
        for coords in ([0,0,250,500],[0,200,1000,1000]):
            with self.assertRaises(ValueError): project(coords,plan,(32,16))
        rows = [{"bucket":{"output":shape}} for shape in [[800,768],[768,768],[800,768]]]
        self.assertEqual(list(batches(rows,2)),[[1],[0,2]])
        with self.assertRaises(ValueError): list(batches([{"bucket":None}],1))


if __name__ == "__main__":
    unittest.main()
