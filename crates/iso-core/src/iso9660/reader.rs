use super::descriptor::{VolumeInfo, read_descriptors};
use super::directory::{Entry, Extent, NameEncoding, parse_directory};
use crate::error::{Error, Result, corrupt};
use std::io::{self, Read, Seek, SeekFrom};

/// Tamanho máximo aceito para um diretório (proteção contra imagens corrompidas).
const MAX_DIR_BYTES: u64 = 64 * 1024 * 1024;
/// Profundidade máxima de diretórios ao percorrer a árvore.
const MAX_DEPTH: usize = 256;

/// Qual árvore de nomes usar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    /// ISO9660 puro (nomes 8.3, maiúsculos).
    Primary,
    /// Joliet (nomes longos em Unicode).
    Joliet,
}

/// Imagem ISO aberta para leitura.
pub struct Iso<R> {
    reader: R,
    info: VolumeInfo,
    root_primary: Entry,
    root_joliet: Option<Entry>,
    namespace: Namespace,
}

impl<R: Read + Seek> Iso<R> {
    /// Abre a imagem. Usa Joliet automaticamente quando disponível.
    pub fn open(mut reader: R) -> Result<Self> {
        let d = read_descriptors(&mut reader)?;
        let namespace = if d.root_joliet.is_some() {
            Namespace::Joliet
        } else {
            Namespace::Primary
        };
        Ok(Iso {
            reader,
            info: d.info,
            root_primary: d.root_primary,
            root_joliet: d.root_joliet,
            namespace,
        })
    }

    pub fn info(&self) -> &VolumeInfo {
        &self.info
    }

    pub fn namespace(&self) -> Namespace {
        self.namespace
    }

    pub fn has_joliet(&self) -> bool {
        self.root_joliet.is_some()
    }

    pub fn set_namespace(&mut self, ns: Namespace) -> Result<()> {
        if ns == Namespace::Joliet && self.root_joliet.is_none() {
            return Err(Error::NoJoliet);
        }
        self.namespace = ns;
        Ok(())
    }

    /// Diretório raiz da árvore selecionada.
    pub fn root(&self) -> Entry {
        match (self.namespace, &self.root_joliet) {
            (Namespace::Joliet, Some(r)) => r.clone(),
            _ => self.root_primary.clone(),
        }
    }

    fn encoding(&self) -> NameEncoding {
        match self.namespace {
            Namespace::Primary => NameEncoding::Ascii,
            Namespace::Joliet => NameEncoding::Ucs2,
        }
    }

    /// Lista o conteúdo de um diretório.
    pub fn read_dir(&mut self, dir: &Entry) -> Result<Vec<Entry>> {
        if !dir.is_dir {
            return Err(Error::NotADirectory(dir.name.clone()));
        }
        let Some(extent) = dir.extents.first() else {
            return Ok(Vec::new());
        };
        if dir.size > MAX_DIR_BYTES {
            return corrupt(format!("diretório grande demais ({} bytes)", dir.size));
        }
        let mut data = vec![0u8; dir.size as usize];
        self.read_at(extent.lba, &mut data)?;
        parse_directory(&data, self.info.block_size, self.encoding())
    }

    /// Resolve um caminho como `/sources/boot.wim`. Tenta o nome exato e,
    /// se não houver, ignora maiúsculas/minúsculas.
    pub fn lookup(&mut self, path: &str) -> Result<Entry> {
        let mut cur = self.root();
        for comp in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if !cur.is_dir {
                return Err(Error::NotADirectory(cur.name));
            }
            let children = self.read_dir(&cur)?;
            let found = children.iter().position(|e| e.name == comp).or_else(|| {
                children
                    .iter()
                    .position(|e| e.name.eq_ignore_ascii_case(comp))
            });
            cur = match found {
                Some(i) => children
                    .into_iter()
                    .nth(i)
                    .ok_or_else(|| Error::NotFound(path.into()))?,
                None => return Err(Error::NotFound(path.to_string())),
            };
        }
        Ok(cur)
    }

    /// Percorre `root` recursivamente (em profundidade), chamando `visit` com o
    /// caminho relativo (ex.: `"sources/boot.wim"`) e a entrada. Se `visit`
    /// retornar `Ok(false)` em um diretório, ele não é aberto.
    pub fn walk<F>(&mut self, root: &Entry, visit: &mut F) -> Result<()>
    where
        F: FnMut(&str, &Entry) -> Result<bool>,
    {
        let mut stack = Vec::new();
        self.walk_inner(root, "", visit, &mut stack)
    }

    fn walk_inner<F>(
        &mut self,
        dir: &Entry,
        prefix: &str,
        visit: &mut F,
        stack: &mut Vec<u32>,
    ) -> Result<()>
    where
        F: FnMut(&str, &Entry) -> Result<bool>,
    {
        if stack.len() >= MAX_DEPTH {
            return corrupt("hierarquia de diretórios profunda demais");
        }
        let lba = dir.extents.first().map_or(0, |e| e.lba);
        if stack.contains(&lba) {
            return corrupt("laço na árvore de diretórios");
        }
        stack.push(lba);
        for child in self.read_dir(dir)? {
            let path = if prefix.is_empty() {
                child.name.clone()
            } else {
                format!("{prefix}/{}", child.name)
            };
            let descend = visit(&path, &child)?;
            if child.is_dir && descend {
                self.walk_inner(&child, &path, visit, stack)?;
            }
        }
        stack.pop();
        Ok(())
    }

    /// Abre um arquivo para leitura sequencial.
    pub fn open_file(&mut self, entry: &Entry) -> Result<FileReader<'_, R>> {
        if entry.is_dir {
            return Err(Error::IsADirectory(entry.name.clone()));
        }
        Ok(FileReader {
            reader: &mut self.reader,
            block_size: u64::from(self.info.block_size),
            extents: entry.extents.clone(),
            idx: 0,
            offset: 0,
        })
    }

    fn read_at(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
        let pos = u64::from(lba) * u64::from(self.info.block_size);
        self.reader.seek(SeekFrom::Start(pos))?;
        self.reader.read_exact(buf)?;
        Ok(())
    }
}

/// Leitor de conteúdo de arquivo (une vários extents de forma transparente).
pub struct FileReader<'a, R> {
    reader: &'a mut R,
    block_size: u64,
    extents: Vec<Extent>,
    idx: usize,
    offset: u64,
}

impl<R: Read + Seek> Read for FileReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(ext) = self.extents.get(self.idx) else {
                return Ok(0);
            };
            let remaining = u64::from(ext.len) - self.offset;
            if remaining == 0 {
                self.idx += 1;
                self.offset = 0;
                continue;
            }
            let want = remaining.min(buf.len() as u64) as usize;
            if want == 0 {
                return Ok(0);
            }
            let pos = u64::from(ext.lba) * self.block_size + self.offset;
            self.reader.seek(SeekFrom::Start(pos))?;
            let n = self.reader.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "imagem truncada",
                ));
            }
            self.offset += n as u64;
            return Ok(n);
        }
    }
}
