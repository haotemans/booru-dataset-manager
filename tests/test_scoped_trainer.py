"""Sampling/coordinate contract, runs without any ML dependency or network."""
import hashlib
import sys
import unittest
from types import SimpleNamespace
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from bdm_train_cpu import checked_supplement, batches, epoch_batches, paired_labels, pick, project, schedule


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

    def test_paired_freezes_do_not_treat_inherited_or_stale_records_as_bilingual(self):
        row=dict(self.row, image_size=[50, 50], cohort_id=9, dataset_caption=True, regions=[], bucket=None)
        main=dict(self.bundle, samples=[row], partition="train")
        other=dict(main, dataset={"id":8,"expected_revision":1})
        english=dict(row, caption="Ready.", image="different-package-part/images/media_5.png")
        other["samples"]=[english]
        self.assertEqual(paired_labels(main, other, "zh")[5]["translation"], "Ready.")
        for key,value in [("cohort_id",11),("image_sha256","c"*64),("caption"," "),
                          ("dataset_caption",False),("regions",[{"text":"東京"}])]:
            with self.subTest(key=key),self.assertRaises(ValueError):
                paired_labels(main, dict(other,samples=[dict(english,**{key:value})]), "zh")
        for bad in [main, dict(other, partition="validation"), dict(other,samples=[])]:
            with self.assertRaises(ValueError): paired_labels(main,bad,"zh")

    def test_epoch_offsets_and_worker_tickets(self):
        rows=[dict(self.row, id=i, bucket={"output":[768, 800 if i%2 else 768]}) for i in range(11)]
        opts=dict(batch_size=2, seed=17, epoch=0, epochs=2, steps=30, batch_offset=0)
        full, checkpoints=schedule(rows, SimpleNamespace(**opts))
        first=epoch_batches(rows,2,17,0)
        second=epoch_batches(rows,2,17,1)
        self.assertNotEqual([[idx for _,idx in b] for b in first],[[idx for _,idx in b] for b in second])
        self.assertEqual(len({i for b in first for _,i in b}),11)
        for b in full:
            self.assertEqual(len({tuple(rows[i]["bucket"]["output"]) for _,i in b}),1)
        for offset in range(len(first)):
            resumed, cursor=schedule(rows, SimpleNamespace(**dict(opts,batch_offset=offset)))
            self.assertEqual(resumed,full[offset:])
            self.assertEqual(cursor,checkpoints[offset:])
        self.assertEqual(checkpoints[-1],{"epoch":2,"batch_offset":0})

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
