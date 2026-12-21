// SPDX-License-Identifier: GPL-3.0-or-later
use super::descriptor::{VolumeInfo, read_descriptors};
use super::directory::{Entry, Extent, NameEncoding, parse_directory};
use crate::boot::{BootInfo, read_catalog, read_hybrid};
use crate::error::{Error, Result, corrupt};
use crate::udf::{Udf, UdfInfo};
use std::collections::{HashMap, HashSet};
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
    /// UDF (ISOs do Windows, arquivos acima de 4 GiB).
    Udf,
}

/// Imagem ISO aberta para leitura.
pub struct Iso<R> {
    reader: R,
    info: VolumeInfo,
    root_primary: Entry,
    root_joliet: Option<Entry>,
    udf: Option<Udf>,
    /// Motivo de o UDF, presente na imagem, não ter podido ser aberto.
    udf_error: Option<String>,
    namespace: Namespace,
}

impl<R: Read + Seek> Iso<R> {
    /// Abre a imagem. Prefere UDF, depois Joliet, depois ISO9660 puro.
    pub fn open(mut reader: R) -> Result<Self> {
        let d = read_descriptors(&mut reader)?;
        let (udf, udf_error) = if d.info.has_udf() {
            match Udf::open(&mut reader) {
                Ok(u) => (Some(u), None),
                Err(e) => (None, Some(e.to_string())),
            }
        } else {
            (None, None)
        };
        let namespace = if udf.is_some() {
            Namespace::Udf
        } else if d.root_joliet.is_some() {
            Namespace::Joliet
        } else {
            Namespace::Primary
        };
        Ok(Iso {
            reader,
            info: d.info,
            root_primary: d.root_primary,
            root_joliet: d.root_joliet,
            udf,
            udf_error,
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

    /// A árvore ISO9660 usa Rock Ridge (nomes longos, permissões e links no estilo Unix)?
    /// Detecta a entrada `SP` no registro `.` do diretório raiz.
    pub fn has_rock_ridge(&mut self) -> bool {
        let Some(ext) = self.root_primary.extents.first().copied() else {
            return false;
        };
        let bs = u64::from(self.info.block_size);
        let mut buf = vec![0u8; 256];
        let ok = self
            .reader
            .seek(SeekFrom::Start(u64::from(ext.lba) * bs))
            .and_then(|_| self.reader.read_exact(&mut buf))
            .is_ok();
        if !ok {
            return false;
        }
        let len = usize::from(buf[0]).min(buf.len());
        let name_len = usize::from(buf[32]);
        // A área de uso do sistema vem depois do nome, alinhada em número par.
        let mut at = 33 + name_len;
        if at % 2 == 1 {
            at += 1;
        }
        len >= at + 7 && &buf[at..at + 2] == b"SP" && buf[at + 4] == 0xbe && buf[at + 5] == 0xef
    }

    /// Dados do volume UDF, se a imagem tiver um UDF legível.
    pub fn udf_info(&self) -> Option<&UdfInfo> {
        self.udf.as_ref().map(Udf::info)
    }

    /// Por que o UDF presente na imagem não pôde ser aberto (se for o caso).
    pub fn udf_error(&self) -> Option<&str> {
        self.udf_error.as_deref()
    }

    pub fn set_namespace(&mut self, ns: Namespace) -> Result<()> {
        match ns {
            Namespace::Joliet if self.root_joliet.is_none() => return Err(Error::NoJoliet),
            Namespace::Udf if self.udf.is_none() => {
                return Err(Error::NoUdf(self.udf_error.clone()));
            }
            _ => {}
        }
        self.namespace = ns;
        Ok(())
    }

    /// Diretório raiz da árvore selecionada.
    pub fn root(&self) -> Entry {
        match (self.namespace, &self.root_joliet, &self.udf) {
            (Namespace::Joliet, Some(r), _) => r.clone(),
            (Namespace::Udf, _, Some(u)) => u.root().clone(),
            _ => self.root_primary.clone(),
        }
    }

    fn encoding(&self) -> NameEncoding {
        match self.namespace {
            Namespace::Primary | Namespace::Udf => NameEncoding::Ascii,
            Namespace::Joliet => NameEncoding::Ucs2,
        }
    }

    /// Lista o conteúdo de um diretório.
    pub fn read_dir(&mut self, dir: &Entry) -> Result<Vec<Entry>> {
        if !dir.is_dir {
            return Err(Error::NotADirectory(dir.name.clone()));
        }
        if dir.size > MAX_DIR_BYTES {
            return corrupt(format!("diretório grande demais ({} bytes)", dir.size));
        }
        let mut data = Vec::with_capacity(dir.size as usize);
        self.file_reader(dir).read_to_end(&mut data)?;
        match (self.namespace, &self.udf) {
            (Namespace::Udf, Some(udf)) => udf.parse_dir(&mut self.reader, &data),
            _ => parse_directory(&data, self.info.block_size, self.encoding()),
        }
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
        stack: &mut Vec<u64>,
    ) -> Result<()>
    where
        F: FnMut(&str, &Entry) -> Result<bool>,
    {
        if stack.len() >= MAX_DEPTH {
            return corrupt("hierarquia de diretórios profunda demais");
        }
        if stack.contains(&dir.node) {
            return corrupt("laço na árvore de diretórios");
        }
        stack.push(dir.node);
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

    /// Informações de boot: catálogo El Torito (com o caminho de cada imagem
    /// de boot na árvore atual) e cabeçalho híbrido MBR/GPT.
    pub fn boot_info(&mut self) -> Result<BootInfo> {
        let hybrid = read_hybrid(&mut self.reader)?;
        let (mut el_torito, mut el_torito_error) = (None, None);
        if let Some(lba) = self.info.boot_catalog_lba {
            match read_catalog(&mut self.reader, lba, self.info.volume_space_blocks) {
                Ok(c) => el_torito = Some(c),
                Err(e) => el_torito_error = Some(e.to_string()),
            }
        }
        if let Some(c) = &mut el_torito {
            let wanted: HashSet<u32> = c.entries.iter().map(|e| e.load_lba).collect();
            let mut found: HashMap<u32, String> = HashMap::new();
            let root = self.root();
            // Uma árvore ilegível não impede mostrar o catálogo, só os caminhos.
            let _ = self.walk(&root, &mut |path, e| {
                // Arquivos vazios não ocupam setor e podem repetir o endereço de outro.
                if let Some(x) = e
                    .extents
                    .first()
                    .filter(|x| !e.is_dir && e.size > 0 && !x.sparse)
                {
                    if wanted.contains(&x.lba) {
                        found.entry(x.lba).or_insert_with(|| format!("/{path}"));
                    }
                }
                Ok(true)
            });
            for e in &mut c.entries {
                e.path = found.get(&e.load_lba).cloned();
            }
        }
        Ok(BootInfo {
            el_torito,
            el_torito_error,
            hybrid,
        })
    }

    /// Abre um arquivo para leitura sequencial.
    pub fn open_file(&mut self, entry: &Entry) -> Result<FileReader<'_, R>> {
        if entry.is_dir {
            return Err(Error::IsADirectory(entry.name.clone()));
        }
        Ok(self.file_reader(entry))
    }

    fn file_reader(&mut self, entry: &Entry) -> FileReader<'_, R> {
        FileReader {
            reader: &mut self.reader,
            block_size: u64::from(self.info.block_size),
            extents: entry.extents.clone(),
            inline: entry.inline_data.clone(),
            idx: 0,
            offset: 0,
        }
    }
}

/// Leitor de conteúdo de arquivo (une vários extents de forma transparente).
pub struct FileReader<'a, R> {
    reader: &'a mut R,
    block_size: u64,
    extents: Vec<Extent>,
    inline: Option<Vec<u8>>,
    idx: usize,
    offset: u64,
}

impl<R: Read + Seek> Read for FileReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(data) = &self.inline {
            let start = usize::try_from(self.offset)
                .unwrap_or(usize::MAX)
                .min(data.len());
            let n = buf.len().min(data.len() - start);
            buf[..n].copy_from_slice(&data[start..start + n]);
            self.offset += n as u64;
            return Ok(n);
        }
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
            if ext.sparse {
                buf[..want].fill(0);
                self.offset += want as u64;
                return Ok(want);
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
