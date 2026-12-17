//! CLI paths, output publication and explicit SSH/pipe selection. The desktop
//! browser uses the same transport and verifies the same frames.
use bdm_infrastructure::remote::{serve, Header, Request, BAD};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::PathBuf,
};

type Result<T> = std::result::Result<T, &'static str>;
const STORE: &str = "Preview requires an unused absolute JPEG output path";
const INVALID: &str = "Unexpected or incomplete bdm-read-v1 response";

fn consume(header: Header, image: &[u8], output: Option<PathBuf>) -> Result<()> {
    if let Some(file) = output {
        let mut out =
            tempfile::NamedTempFile::new_in(file.parent().ok_or(STORE)?).map_err(|_| STORE)?;
        out.write_all(image)
            .and_then(|_| out.as_file().sync_all())
            .map_err(|_| STORE)?;
        out.persist_noclobber(file).map_err(|_| STORE)?;
    }
    println!("{}", serde_json::to_string(&header).map_err(|_| INVALID)?);
    Ok(())
}

pub(super) fn run(operation: &str, mut args: impl Iterator<Item = String>) -> Result<()> {
    let server = operation == "remote-read-serve";
    let mut options = BTreeMap::new();
    let mut pipe = false;
    while let Some(key) = args.next() {
        if !server && key == "--reply-stdin" && !pipe {
            pipe = true;
            continue;
        }
        let allowed = if server {
            matches!(
                key.as_str(),
                "--catalog" | "--project-root" | "--library-root"
            )
        } else {
            matches!(key.as_str(), "--host" | "--input" | "--output")
        };
        if !allowed || options.insert(key, args.next().ok_or(BAD)?).is_some() {
            return Err(BAD);
        }
    }
    let path = |key: &str| -> Result<PathBuf> {
        let value = PathBuf::from(options.get(key).ok_or(BAD)?);
        value.is_absolute().then_some(value).ok_or(BAD)
    };
    if server {
        return serve(
            &path("--catalog")?,
            &path("--project-root")?,
            &path("--library-root")?,
            &Request::read(io::stdin().lock())?,
            io::stdout().lock(),
        );
    }
    let host = options.get("--host");
    if host.is_some() == pipe {
        return Err(BAD);
    }
    let request = match options.get("--input").ok_or(BAD)?.as_str() {
        "-" if !pipe => Request::read(io::stdin().lock())?,
        "-" => return Err(BAD),
        file => Request::read(fs::File::open(file).map_err(|_| BAD)?)?,
    };
    let output = options
        .get("--output")
        .map(|_| path("--output"))
        .transpose()?;
    if request.needs_output() != output.is_some()
        || output.as_ref().is_some_and(|p| {
            p.symlink_metadata().is_ok()
                || !p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                })
        })
    {
        return Err(STORE);
    }
    let (header, image) = if let Some(alias) = host {
        request.fetch(alias)?
    } else {
        request.receive(io::stdin().lock())?
    };
    consume(header, &image, output)
}
