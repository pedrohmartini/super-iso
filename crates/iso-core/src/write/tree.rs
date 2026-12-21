// SPDX-License-Identifier: GPL-3.0-or-later
//! Árvore virtual de arquivos a gravar.

use crate::datetime::DateTime;
use crate::error::{Error, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// De onde vêm os bytes de um arquivo.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Source {
    /// Arquivo em disco, lido (em streaming) na hora de gravar.
    Path(PathBuf),
    /// Bytes em memória.
    Memory(Arc<[u8]>),
    /// `n` bytes zero (útil em testes e para arquivos esparsos).
    Zeros(u64),
    /// Trechos de outra imagem ISO (usado ao editar uma ISO existente).
    /// Cada trecho é `(deslocamento, tamanho)`; deslocamento [`HOLE`] lê-se como zeros.
    Image {
        path: PathBuf,
        ranges: Arc<[(u64, u64)]>,
    },
}

/// Deslocamento que marca um trecho esparso (sem dados) em [`Source::Image`].
pub const HOLE: u64 = u64::MAX;

impl Source {
    pub fn path(p: impl Into<PathBuf>) -> Self {
        Source::Path(p.into())
    }

    pub fn memory(data: impl Into<Arc<[u8]>>) -> Self {
        Source::Memory(data.into())
    }

    /// Trechos `(deslocamento, tamanho)` de uma imagem existente.
    pub fn image(path: impl Into<PathBuf>, ranges: Vec<(u64, u64)>) -> Self {
        Source::Image {
            path: path.into(),
            ranges: ranges.into(),
        }
    }
}

/// Atributos POSIX gravados com Rock Ridge (permissões, dono, link simbólico).
#[derive(Debug, Clone, Default)]
pub struct Attrs {
    /// Permissões (e opcionalmente o tipo); `None` usa 0644 para arquivos e 0755 para pastas.
    pub mode: Option<u32>,
    pub nlink: Option<u32>,
    pub uid: u32,
    pub gid: u32,
    pub atime: Option<DateTime>,
    pub ctime: Option<DateTime>,
    /// Destino, se o nó for um link simbólico.
    pub symlink: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct FileNode {
    pub source: Source,
    pub size: u64,
    pub mtime: Option<DateTime>,
    pub attrs: Attrs,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DirNode {
    pub children: BTreeMap<String, Node>,
    pub mtime: Option<DateTime>,
    pub attrs: Attrs,
}

impl Node {
    pub(crate) fn attrs_mut(&mut self) -> &mut Attrs {
        match self {
            Node::Dir(d) => &mut d.attrs,
            Node::File(f) => &mut f.attrs,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    Dir(DirNode),
    File(FileNode),
}

/// Valida um componente de caminho.
pub(crate) fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(Error::InvalidName(format!("{name:?}")));
    }
    Ok(())
}

fn components(path: &str) -> Result<Vec<&str>> {
    let comps: Vec<&str> = path
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    comps.iter().try_for_each(|c| check_name(c))?;
    Ok(comps)
}

impl DirNode {
    /// Cria os diretórios de `comps` (como `mkdir -p`) e devolve o último.
    pub(crate) fn make_dirs(&mut self, comps: &[&str]) -> Result<&mut DirNode> {
        let mut cur = self;
        for c in comps {
            let node = cur
                .children
                .entry((*c).to_string())
                .or_insert_with(|| Node::Dir(DirNode::default()));
            cur = match node {
                Node::Dir(d) => d,
                Node::File(_) => {
                    return Err(Error::InvalidName(format!(
                        "{c:?} é um arquivo, não um diretório"
                    )));
                }
            };
        }
        Ok(cur)
    }

    pub(crate) fn add_dir(&mut self, path: &str) -> Result<()> {
        let comps = components(path)?;
        self.make_dirs(&comps).map(|_| ())
    }

    pub(crate) fn add_file(&mut self, path: &str, file: FileNode) -> Result<()> {
        let comps = components(path)?;
        let Some((name, parents)) = comps.split_last() else {
            return Err(Error::InvalidName(format!("{path:?}")));
        };
        let dir = self.make_dirs(parents)?;
        if matches!(dir.children.get(*name), Some(Node::Dir(_))) {
            return Err(Error::InvalidName(format!(
                "{path:?} já existe como diretório"
            )));
        }
        dir.children.insert((*name).to_string(), Node::File(file));
        Ok(())
    }

    /// Retira (sem descartar) um nó, para renomear/mover.
    pub(crate) fn take(&mut self, path: &str) -> Result<Option<Node>> {
        let comps = components(path)?;
        let Some((name, parents)) = comps.split_last() else {
            return Err(Error::InvalidName(format!("{path:?}")));
        };
        let mut cur = self;
        for c in parents {
            cur = match cur.children.get_mut(*c) {
                Some(Node::Dir(d)) => d,
                _ => return Ok(None),
            };
        }
        Ok(cur.children.remove(*name))
    }

    /// Coloca um nó em `path`, criando os diretórios pais. Falha se já existir.
    pub(crate) fn put(&mut self, path: &str, node: Node) -> Result<()> {
        let comps = components(path)?;
        let Some((name, parents)) = comps.split_last() else {
            return Err(Error::InvalidName(format!("{path:?}")));
        };
        let dir = self.make_dirs(parents)?;
        if dir.children.contains_key(*name) {
            return Err(Error::InvalidName(format!("{path:?} já existe")));
        }
        dir.children.insert((*name).to_string(), node);
        Ok(())
    }

    pub(crate) fn dir_mut(&mut self, path: &str) -> Result<&mut DirNode> {
        let comps = components(path)?;
        self.make_dirs(&comps)
    }

    pub(crate) fn remove(&mut self, path: &str) -> Result<bool> {
        let comps = components(path)?;
        let Some((name, parents)) = comps.split_last() else {
            return Err(Error::InvalidName(format!("{path:?}")));
        };
        let mut cur = self;
        for c in parents {
            cur = match cur.children.get_mut(*c) {
                Some(Node::Dir(d)) => d,
                _ => return Ok(false),
            };
        }
        Ok(cur.children.remove(*name).is_some())
    }

    /// Copia recursivamente `disk` para `dest` (dentro da árvore).
    /// Links simbólicos e arquivos especiais são ignorados e listados em `warnings`.
    pub(crate) fn add_from_disk(
        &mut self,
        disk: &Path,
        dest: &str,
        warnings: &mut Vec<String>,
        rock_ridge: bool,
    ) -> Result<()> {
        let comps = components(dest)?;
        let target = self.make_dirs(&comps)?;
        if let Ok(m) = fs::metadata(disk).and_then(|m| m.modified()) {
            target.mtime.get_or_insert(DateTime::from_system_time(m));
        }
        import_dir(target, disk, warnings, rock_ridge, 0)
    }
}

fn import_dir(
    dir: &mut DirNode,
    disk: &Path,
    warnings: &mut Vec<String>,
    rock_ridge: bool,
    depth: usize,
) -> Result<()> {
    if depth > 256 {
        return Err(Error::InvalidName(format!(
            "{}: hierarquia profunda demais",
            disk.display()
        )));
    }
    let mut entries: Vec<_> = fs::read_dir(disk)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let path = e.path();
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            return Err(Error::InvalidName(format!(
                "{}: nome não é UTF-8",
                path.display()
            )));
        };
        check_name(&name)?;
        let meta = fs::symlink_metadata(&path)?;
        let mtime = meta.modified().ok().map(DateTime::from_system_time);
        let attrs = if rock_ridge {
            disk_attrs(&meta)
        } else {
            Attrs::default()
        };
        if meta.is_dir() {
            let mut sub = DirNode {
                mtime,
                attrs,
                ..DirNode::default()
            };
            import_dir(&mut sub, &path, warnings, rock_ridge, depth + 1)?;
            dir.children.insert(name, Node::Dir(sub));
        } else if meta.is_file() {
            dir.children.insert(
                name,
                Node::File(FileNode {
                    source: Source::Path(path),
                    size: meta.len(),
                    mtime,
                    attrs,
                }),
            );
        } else if rock_ridge && meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let Some(target) = target.to_str() else {
                return Err(Error::InvalidName(format!(
                    "{}: destino do link não é UTF-8",
                    path.display()
                )));
            };
            dir.children.insert(
                name,
                Node::File(FileNode {
                    source: Source::Memory(Arc::from(&[][..])),
                    size: 0,
                    mtime,
                    attrs: Attrs {
                        symlink: Some(target.to_string()),
                        ..attrs
                    },
                }),
            );
        } else {
            warnings.push(format!(
                "ignorado (link simbólico ou arquivo especial): {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Permissões e dono do arquivo no disco (só em Unix).
fn disk_attrs(meta: &fs::Metadata) -> Attrs {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Attrs {
            mode: Some(meta.mode() & 0o7777),
            nlink: None,
            uid: meta.uid(),
            gid: meta.gid(),
            atime: Some(DateTime::from_unix(meta.atime())),
            ctime: Some(DateTime::from_unix(meta.ctime())),
            symlink: None,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Attrs::default()
    }
}
