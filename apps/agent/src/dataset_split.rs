//! Offline manifest planning; never opens or changes a catalog.
use bdm_domain::dataset_split::{partition_assets, Assignment, Partition, SPLIT_ALGORITHM};
use serde::{
    de::{Error as _, IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    error::Error,
    fmt,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    marker::PhantomData,
};

const MAX_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ASSETS: usize = 1_000_000;
const MAX_LINKS: usize = 4_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_ASSETS>")]
    asset_ids: Vec<i64>,
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_LINKS>")]
    links: Vec<[i64; 2]>,
    seed: u64,
    validation_basis_points: u16,
}

pub(crate) fn bounded_vec<'de, D, T, const LIMIT: usize>(input: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Bounded<T, const LIMIT: usize>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>, const LIMIT: usize> Visitor<'de> for Bounded<T, LIMIT> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "an array with at most {LIMIT} items")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Vec<T>, A::Error> {
            let initial_capacity = sequence.size_hint().unwrap_or(0).min(LIMIT).min(4_096);
            let mut items = Vec::with_capacity(initial_capacity);
            while items.len() < LIMIT {
                let Some(item) = sequence.next_element()? else {
                    return Ok(items);
                };
                items.push(item);
            }
            if sequence.next_element::<IgnoredAny>()?.is_some() {
                return Err(A::Error::invalid_length(LIMIT + 1, &self));
            }
            Ok(items)
        }
    }

    input.deserialize_seq(Bounded::<T, LIMIT>(PhantomData))
}

#[derive(Serialize)]
struct Report {
    algorithm: &'static str,
    seed: u64,
    validation_basis_points: u16,
    train_count: usize,
    validation_count: usize,
    assignments: Vec<Assignment>,
}

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let usage = "Usage: bdm dataset-split --input FILE|-";
    if args.next().as_deref() != Some("--input") {
        return Err(usage.into());
    }
    let file = args.next().ok_or(usage)?;
    if args.next().is_some() {
        return Err(usage.into());
    }
    if file == "-" {
        write_report(io::stdin().lock(), io::stdout().lock())?;
    } else {
        write_report(File::open(file)?, io::stdout().lock())?;
    }
    Ok(())
}

fn write_report(input: impl Read, output: impl Write) -> Result<(), Box<dyn Error>> {
    let mut bounded = BufReader::new(input).take(MAX_INPUT_BYTES + 1);
    let parsed = serde_json::from_reader::<_, Plan>(&mut bounded);
    if bounded.limit() == 0 {
        return Err("Split input exceeds 128 MiB".into());
    }
    let plan = parsed.map_err(|error| {
        format!(
            "Invalid split input at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    let assignments = partition_assets(
        plan.asset_ids,
        plan.links,
        plan.seed,
        plan.validation_basis_points,
    )?;
    let validation_count = assignments
        .iter()
        .filter(|row| row.partition == Partition::Validation)
        .count();
    let report = Report {
        algorithm: SPLIT_ALGORITHM,
        seed: plan.seed,
        validation_basis_points: plan.validation_basis_points,
        train_count: assignments.len() - validation_count,
        validation_count,
        assignments,
    };
    let mut output = BufWriter::new(output);
    serde_json::to_writer(&mut output, &report)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_sequences_fail_at_the_first_excess_item() {
        let parse = |s: &str| bounded_vec::<_, i64, 2>(&mut serde_json::Deserializer::from_str(s));
        assert_eq!(parse("[3,1]").unwrap(), [3, 1]);
        assert!(parse("[]").unwrap().is_empty());
        let error = parse("[3,1,2,not_parsed]").unwrap_err();
        assert!(error.to_string().contains("invalid length 3"));
    }
}
