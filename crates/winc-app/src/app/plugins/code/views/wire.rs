//! 文档快照和图块的本机传输。读取图块只使用创建时保留的文件句柄。

use super::*;
use std::io::{Read, Write};
use tempfile::{NamedTempFile, TempDir};
use winc_backend::fs;
use winc_preview::image::Pixels;

pub(super) struct Lease {
    file: NamedTempFile,
    _dir: TempDir,
    bytes: usize,
}

impl Lease {
    /// 在私有目录中准备输入快照或空的输出文件。
    pub fn new(input: Option<Input>) -> Option<Self> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(PermissionsExt::from_mode(0o700));
        }
        let dir = builder.prefix("winc-view-").tempdir().ok()?;
        let mut file = NamedTempFile::new_in(dir.path()).ok()?;
        let bytes = if let Some(input) = input {
            let data = fs::FileAccess {
                root: input.root.as_deref(),
                limit: FILE,
                session: input.bound.session.as_ref(),
                deadline: input.deadline,
                cancelled: &|| !input.bound.valid() || input.alive.strong_count() == 0,
            }
            .transfer(&input.path, None)
            .ok()?;
            file.write_all(&data).ok()?;
            data.len()
        } else {
            0
        };
        Some(Self {
            file,
            _dir: dir,
            bytes,
        })
    }

    fn json(&self, token: u64, input: bool) -> Option<Json> {
        let mut fields = vec![
            ("token", number(token)),
            ("path", string(self.file.path().to_str()?)),
            ("remote", Json::Null),
        ];
        if input {
            fields.push(("bytes", number(self.bytes as u64)));
        }
        Some(Json::object(fields))
    }

    fn pixels(mut self, result: &Json, token: u64, bytes: usize) -> Option<Vec<u8>> {
        if result.get("token") != Some(&number(token))
            || result.get("bytes") != Some(&number(bytes as u64))
        {
            return None;
        }
        let valid = |file: &NamedTempFile| -> Option<()> {
            let held = file.as_file().metadata().ok()?;
            let path = fs::symlink_metadata(file.path()).ok()?;
            if !path.is_file() || path.len != bytes as u64 || held.len() != path.len {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let id = path.unix?;
                if (held.dev(), held.ino(), held.nlink()) != (id.dev, id.ino, 1) {
                    return None;
                }
            }
            Some(())
        };
        valid(&self.file)?;
        let mut data = vec![0; bytes];
        self.file.read_exact(&mut data).ok()?;
        valid(&self.file)?;
        Some(data)
    }
}

pub(super) struct Input {
    pub path: PathBuf,
    pub root: Option<PathBuf>,
    pub deadline: Instant,
    pub bound: workspace::Receipt,
    pub alive: std::sync::Weak<()>,
}

fn array<const N: usize>(values: [u32; N]) -> Json {
    Json::Array(values.into_iter().map(|v| number(u64::from(v))).collect())
}

impl Job {
    /// 仅向持有当前节点的进程发送本次请求的文件凭据。
    pub fn request(&self, mount: &Mount, page: &PluginPage) -> Option<String> {
        let mut fields = vec![
            ("view", number(self.view)),
            ("snapshot", number(mount.snapshot)),
        ];
        let method = match self.kind {
            Kind::Layout => {
                let input = if let Some(path) = &page.file {
                    let (path, remote) = place::file_fields(Some(path));
                    if path == Json::Null && remote == Json::Null {
                        return None;
                    }
                    Json::object([
                        ("kind", string("file")),
                        ("path", path),
                        ("remote", remote),
                        ("content", self.lease.as_ref()?.json(self.token, true)?),
                    ])
                } else {
                    Json::object([("kind", string("generated"))])
                };
                fields.extend([
                    ("page", string(&page.page)),
                    ("tab", number(page.doc.0)),
                    ("id", string(&mount.id)),
                    ("input", input),
                ]);
                "winc/viewLayout"
            }
            Kind::Tile(d) => {
                fields.extend([
                    ("index", number(d.tile.index as u64)),
                    ("size", array(d.tile.size)),
                    ("rect", array(d.tile.rect)),
                    ("scale", Json::Number(d.scale)),
                    ("devicePixelRatio", Json::Number(f64::from(mount.port.dpr))),
                ]);
                if mount.spec.file {
                    fields.push(("format", string("rgbaFile")));
                    fields.push(("target", self.lease.as_ref()?.json(self.token, false)?));
                } else {
                    fields.push(("format", string("rgbaBase64")))
                }
                "winc/viewTile"
            }
            Kind::Layer(k) => {
                fields.extend([
                    ("index", number(k.index as u64)),
                    ("start", number(k.start as u64)),
                    ("kind", string("text")),
                    ("geometry", Json::Bool(k.geometry)),
                ]);
                "winc/viewLayer"
            }
        };
        Some(
            Json::object([
                ("jsonrpc", string("2.0")),
                ("id", number(self.id)),
                ("method", string(method)),
                ("params", Json::object(fields)),
            ])
            .compact(),
        )
    }
}

pub(super) enum Answer {
    Layout(Book),
    Pixels(Pixels),
    Text(Box<text::Layer>),
}

pub(super) fn decode(
    body: &str,
    kind: Kind,
    token: u64,
    lease: Option<Lease>,
    spec: DocumentSpec,
    partial: Option<Box<text::Layer>>,
    pages: usize,
) -> Option<Answer> {
    let message = Json::parse(body)?;
    if message.get("error").is_some() || message.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    let result = message.get("result")?;
    Some(match kind {
        Kind::Layout => Answer::Layout(Book::read(result, spec)?),
        Kind::Tile(d) => {
            let tile = d.tile;
            let bytes = tile.bytes();
            let rgba = if spec.file {
                lease?.pixels(result, token, bytes)?
            } else {
                let data = result.get("data")?.as_str()?;
                if data.len() != bytes.div_ceil(3) * 4 {
                    return None;
                }
                base64::decode(data)?
            };
            if rgba.len() != bytes {
                return None;
            }
            Answer::Pixels(Pixels {
                width: tile.rect[2],
                height: tile.rect[3],
                rgba,
            })
        }
        Kind::Layer(k) => {
            if body.len() > LAYER && result.compact().len() > LAYER {
                return None;
            }
            let mut layer = partial.unwrap_or_default();
            layer.extend(result, k, pages)?;
            Answer::Text(layer)
        }
    })
}

#[cfg(test)]
#[test]
fn tile_lease_rejects_crossed_tokens_and_short_writes() {
    let reply = Json::object([("token", number(23)), ("bytes", number(4))]);
    for (n, token) in [(4, 22), (3, 23), (4, 23)] {
        let lease = Lease::new(None).unwrap();
        let path = lease.file.path().to_owned();
        lease.file.as_file().set_len(n).unwrap();
        assert_eq!(
            lease.pixels(&reply, token, 4).is_some(),
            n == 4 && token == 23
        );
        assert!(fs::symlink_metadata(&path).is_err());
    }
}
