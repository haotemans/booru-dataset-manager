//! Read-only projections for the reviewed working image, not a crop policy.
//! Each tier is an alternative configuration, never four exported copies.
use super::Prepared;
use bdm_domain::{
    dataset_split::Partition,
    training::{plan, RESOLUTIONS},
};
use serde::{ser::SerializeSeq, Serialize, Serializer};
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct TierProjection {
    pub resolution: u32,
    /// Assigned images which the existing no-upscale planner rejects at this tier.
    pub unbucketed: usize,
    /// Number of accepted images for which the trainer would trim resized pixels.
    pub trainer_trimmed: usize,
    #[serde(serialize_with = "serialize_bins")]
    pub bins: BTreeMap<(u32, u32), SplitCounts>,
}

#[derive(Debug, Default, Serialize)]
pub struct SplitCounts {
    pub train: usize,
    pub validation: usize,
}

fn serialize_bins<S: Serializer>(
    bins: &BTreeMap<(u32, u32), SplitCounts>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Bin<'a> {
        width: u32,
        height: u32,
        #[serde(flatten)]
        counts: &'a SplitCounts,
    }
    let mut seq = serializer.serialize_seq(Some(bins.len()))?;
    for (&(width, height), counts) in bins {
        seq.serialize_element(&Bin {
            width,
            height,
            counts,
        })?;
    }
    seq.end()
}

#[derive(Debug)]
pub(super) struct Projections(pub(super) [TierProjection; RESOLUTIONS.len()]);

impl Default for Projections {
    fn default() -> Self {
        Self(RESOLUTIONS.map(|resolution| TierProjection {
            resolution,
            unbucketed: 0,
            trainer_trimmed: 0,
            bins: BTreeMap::new(),
        }))
    }
}

impl Projections {
    pub(super) fn add(&mut self, prepared: &Prepared) {
        for assignment in &prepared.plan.assignments {
            let (w, h) = prepared.sources[&assignment.split.asset_id].dimensions;
            for tier in &mut self.0 {
                tier.record(w, h, assignment.split.partition);
            }
        }
    }
}

impl TierProjection {
    fn record(&mut self, w: u32, h: u32, split: Partition) {
        let Ok(geometry) = plan(w, h, self.resolution) else {
            self.unbucketed += 1;
            return;
        };
        self.trainer_trimmed += usize::from(geometry.resized != geometry.output);
        let [width, height] = geometry.output;
        let counts = self.bins.entry((width, height)).or_default();
        match split {
            Partition::Train => counts.train += 1,
            Partition::Validation => counts.validation += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_native_shapes_can_share_a_bucket_without_hiding_trim_or_split() {
        let mut tiers = Projections::default();
        let t = &mut tiers.0[1];
        assert_eq!(t.resolution, 1024);
        t.record(801, 805, Partition::Validation);
        t.record(800, 800, Partition::Train);
        t.record(0, 805, Partition::Train);
        t.record(200, 200, Partition::Validation);
        assert_eq!(t.bins.len(), 1);
        let bin = &t.bins[&(800, 800)];
        assert_eq!((bin.train, bin.validation), (1, 1));
        assert_eq!((t.trainer_trimmed, t.unbucketed), (1, 2));
    }
}
