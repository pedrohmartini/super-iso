// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use iso_core::{
    BootImage, BootInfo, BuildOptions, DateTime, EditOptions, Entry, HybridMode, HybridOptions,
    Iso, IsoBuilder, IsoEditor, IsoLevel, MbrCode, Namespace, Platform, Source, mbr_type_name,
};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "superiso",
    version,
    about = "Cria e edita imagens ISO com segurança"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Ns {
    /// UDF se existir, senão Rock Ridge, senão Joliet, senão ISO9660 puro
    Auto,
    /// ISO9660 puro (nomes 8.3)
    Primary,
    /// Joliet (nomes longos/Unicode)
    Joliet,
    /// Rock Ridge (nomes longos, permissões e links das ISOs de Linux)
    #[value(name = "rockridge")]
    RockRidge,
    /// UDF (ISOs do Windows)
    Udf,
}

#[derive(Clone, Copy, ValueEnum)]
enum Hybrid {
    /// Tabela MBR com a ISO e a imagem EFI
    Mbr,
    /// MBR protetivo + GPT (UEFI moderno)
    Gpt,
}

#[derive(Clone, Copy, ValueEnum)]
enum Level {
    #[value(name = "1")]
    L1,
    #[value(name = "2")]
    L2,
    #[value(name = "3")]
    L3,
}

#[derive(Subcommand)]
enum Command {
    /// Cria uma ISO (ISO9660 + Joliet, com boot opcional) a partir de uma pasta
    Build {
        /// Pasta cujo conteúdo vira a raiz da imagem
        dir: PathBuf,
        /// Arquivo ISO a criar
        #[arg(short, long)]
        output: PathBuf,
        /// Rótulo do volume
        #[arg(long, default_value = "CDROM")]
        volume_id: String,
        /// Não gera a árvore Joliet (nomes longos para o Windows)
        #[arg(long)]
        no_joliet: bool,
        /// Grava Rock Ridge: nomes longos, permissões, dono e links simbólicos (ISOs de Linux)
        #[arg(long)]
        rock_ridge: bool,
        /// Grava também UDF 1.02 (como as ISOs do Windows; necessário para arquivos > 4 GiB no Windows)
        #[arg(long)]
        udf: bool,
        /// Nível de nomes ISO9660 (o 3 permite arquivos acima de 4 GiB)
        #[arg(long, value_enum, default_value = "3")]
        level: Level,
        /// Imagem de boot BIOS (caminho dentro da pasta, ex.: boot/etfsboot.com)
        #[arg(long, value_name = "CAMINHO")]
        boot_bios: Option<String>,
        /// Imagem de boot UEFI (ex.: efi/boot/efiboot.img)
        #[arg(long, value_name = "CAMINHO")]
        boot_efi: Option<String>,
        /// Setores de 512 B carregados na imagem BIOS (padrão: 4)
        #[arg(long)]
        boot_load_size: Option<u16>,
        /// Grava a "boot info table" na imagem BIOS (isolinux)
        #[arg(long)]
        boot_info_table: bool,
        /// Arquivo de até 32 KiB para os primeiros setores (ex.: MBR híbrido pronto)
        #[arg(long, value_name = "ARQUIVO", conflicts_with = "hybrid")]
        system_area: Option<PathBuf>,
        /// Gera o MBR/GPT para a ISO poder ser gravada direto num pendrive (dd)
        #[arg(long, value_enum)]
        hybrid: Option<Hybrid>,
        /// Código de boot do MBR (até 432 bytes, ex.: isohdpfx.bin ou boot_hybrid.img).
        /// Padrão com --boot-info-table: o código do isolinux embutido
        #[arg(long, value_name = "ARQUIVO", requires = "hybrid")]
        mbr_code: Option<PathBuf>,
        /// Data fixa em segundos Unix (imagens reproduzíveis); também lê SOURCE_DATE_EPOCH
        #[arg(long)]
        timestamp: Option<i64>,
        /// Não reabre e confere a imagem depois de gravar
        #[arg(long)]
        no_verify: bool,
        /// Sobrescreve o arquivo de saída se ele já existir
        #[arg(short, long)]
        force: bool,
    },
    /// Edita uma ISO existente (adiciona, remove, move arquivos) mantendo o boot
    Edit {
        iso: PathBuf,
        /// Grava a ISO editada neste arquivo (a original não é tocada)
        #[arg(short, long, conflicts_with = "in_place")]
        output: Option<PathBuf>,
        /// Substitui a própria ISO (só depois de a nova imagem ser gravada e conferida)
        #[arg(long)]
        in_place: bool,
        /// Remove um arquivo ou pasta da ISO (pode repetir)
        #[arg(long, value_name = "CAMINHO")]
        rm: Vec<String>,
        /// Move ou renomeia dentro da ISO: --mv ORIGEM DESTINO (pode repetir)
        #[arg(long, num_args = 2, value_names = ["ORIGEM", "DESTINO"])]
        mv: Vec<String>,
        /// Cria uma pasta vazia (pode repetir)
        #[arg(long, value_name = "CAMINHO")]
        mkdir: Vec<String>,
        /// Adiciona ou substitui um arquivo: --add ARQUIVO DESTINO (pode repetir).
        /// Se DESTINO terminar em / ou for uma pasta, usa o nome do arquivo.
        #[arg(long, num_args = 2, value_names = ["ARQUIVO", "DESTINO"])]
        add: Vec<String>,
        /// Adiciona o conteúdo de uma pasta: --add-dir PASTA DESTINO (pode repetir)
        #[arg(long, num_args = 2, value_names = ["PASTA", "DESTINO"])]
        add_dir: Vec<String>,
        /// Novo rótulo do volume
        #[arg(long)]
        label: Option<String>,
        /// Em ISOs com Rock Ridge, descarta nomes longos, permissões e links (padrão: preserva)
        #[arg(long)]
        drop_rock_ridge: bool,
        /// Só mostra o que seria feito
        #[arg(long)]
        dry_run: bool,
        /// Não reabre e confere a imagem depois de gravar
        #[arg(long)]
        no_verify: bool,
        /// Sobrescreve o arquivo de saída se ele já existir
        #[arg(short, long)]
        force: bool,
    },
    /// Mostra informações do volume (rótulo, tamanho, Joliet, boot, UDF)
    Info { iso: PathBuf },
    /// Mostra como a imagem inicia: El Torito (BIOS/UEFI) e MBR/GPT híbrido
    BootInfo {
        iso: PathBuf,
        #[arg(long, value_enum, default_value = "auto")]
        names: Ns,
    },
    /// Lista arquivos e diretórios
    Ls {
        iso: PathBuf,
        /// Diretório a listar
        #[arg(default_value = "/")]
        path: String,
        /// Formato longo (tamanho e data)
        #[arg(short, long)]
        long: bool,
        /// Recursivo
        #[arg(short = 'R', long)]
        recursive: bool,
        #[arg(long, value_enum, default_value = "auto")]
        names: Ns,
    },
    /// Extrai arquivos ou diretórios para uma pasta
    Extract {
        iso: PathBuf,
        /// Caminho dentro da ISO (padrão: tudo)
        #[arg(default_value = "/")]
        path: String,
        /// Pasta de destino
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Mostra cada arquivo extraído
        #[arg(short, long)]
        verbose: bool,
        #[arg(long, value_enum, default_value = "auto")]
        names: Ns,
    },
    /// Escreve o conteúdo de um arquivo da ISO na saída padrão
    Cat {
        iso: PathBuf,
        path: String,
        #[arg(long, value_enum, default_value = "auto")]
        names: Ns,
    },
}

/// Como `println!`, mas encerra em silêncio se a saída for fechada
/// (ex.: `superiso ls x.iso | head`), em vez de entrar em pânico.
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if let Err(e) = writeln!(io::stdout().lock(), $($arg)*) {
            std::process::exit(if e.kind() == io::ErrorKind::BrokenPipe { 0 } else { 1 });
        }
    }};
}

fn main() {
    if let Err(e) = run() {
        eprintln!("erro: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Build {
            dir,
            output,
            volume_id,
            no_joliet,
            rock_ridge,
            udf,
            level,
            boot_bios,
            boot_efi,
            boot_load_size,
            boot_info_table,
            system_area,
            hybrid,
            mbr_code,
            timestamp,
            no_verify,
            force,
        } => build(&BuildArgs {
            dir,
            output,
            volume_id,
            no_joliet,
            rock_ridge,
            udf,
            level,
            boot_bios,
            boot_efi,
            boot_load_size,
            boot_info_table,
            system_area,
            hybrid,
            mbr_code,
            timestamp,
            no_verify,
            force,
        }),
        Command::Edit {
            iso,
            output,
            in_place,
            rm,
            mv,
            mkdir,
            add,
            add_dir,
            label,
            drop_rock_ridge,
            dry_run,
            no_verify,
            force,
        } => edit(&EditArgs {
            iso,
            output,
            in_place,
            rm,
            mv,
            mkdir,
            add,
            add_dir,
            label,
            drop_rock_ridge,
            dry_run,
            no_verify,
            force,
        }),
        Command::Info { iso } => info(&iso),
        Command::BootInfo { iso, names } => boot_info(&iso, names),
        Command::Ls {
            iso,
            path,
            long,
            recursive,
            names,
        } => ls(&iso, &path, long, recursive, names),
        Command::Extract {
            iso,
            path,
            output,
            verbose,
            names,
        } => extract(&iso, &path, &output, verbose, names),
        Command::Cat { iso, path, names } => cat(&iso, &path, names),
    }
}

fn open(path: &Path, names: Ns) -> Result<Iso<BufReader<File>>> {
    let f =
        File::open(path).with_context(|| format!("não foi possível abrir {}", path.display()))?;
    let mut iso = Iso::open(BufReader::with_capacity(256 * 1024, f))
        .with_context(|| format!("falha ao ler {}", path.display()))?;
    match names {
        Ns::Auto => {}
        Ns::Primary => iso.set_namespace(Namespace::Primary)?,
        Ns::Joliet => iso.set_namespace(Namespace::Joliet)?,
        Ns::RockRidge => iso.set_namespace(Namespace::RockRidge)?,
        Ns::Udf => iso.set_namespace(Namespace::Udf)?,
    }
    Ok(iso)
}

fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn info(path: &Path) -> Result<()> {
    let iso = open(path, Ns::Auto)?;
    let i = iso.info();
    let opt = |s: &str| {
        if s.is_empty() {
            "-".to_string()
        } else {
            s.to_string()
        }
    };
    outln!("Rótulo:        {}", opt(&i.volume_id));
    outln!("Sistema:       {}", opt(&i.system_id));
    outln!("Publicador:    {}", opt(&i.publisher_id));
    outln!("Aplicativo:    {}", opt(&i.application_id));
    outln!(
        "Tamanho:       {} ({} blocos de {} B)",
        human(i.volume_size_bytes()),
        i.volume_space_blocks,
        i.block_size
    );
    if let Some(d) = i.created {
        outln!("Criada em:     {d}");
    }
    if let Some(d) = i.modified {
        outln!("Modificada em: {d}");
    }
    match i.joliet_level {
        Some(l) => outln!("Joliet:        sim (nível {l})"),
        None => outln!("Joliet:        não"),
    }
    match i.boot_catalog_lba {
        Some(l) => outln!("Bootável:      sim (El Torito, catálogo no setor {l})"),
        None => outln!("Bootável:      não (sem El Torito)"),
    }
    if let Some(u) = iso.udf_info() {
        let rev = u
            .revision_string()
            .map_or(String::new(), |r| format!(" {r}"));
        outln!(
            "UDF:           sim{rev} (rótulo {:?}, {} partição(ões))",
            u.volume_id,
            u.partition_count
        );
    } else if let Some(why) = iso.udf_error() {
        outln!("UDF:           presente, mas não pôde ser lido ({why})");
    } else {
        outln!("UDF:           não");
    }
    outln!(
        "Nomes:         {}",
        match iso.namespace() {
            Namespace::Udf => "UDF",
            Namespace::Joliet => "Joliet",
            Namespace::RockRidge => "Rock Ridge",
            Namespace::Primary => "ISO9660",
        }
    );
    Ok(())
}

struct BuildArgs {
    dir: PathBuf,
    output: PathBuf,
    volume_id: String,
    no_joliet: bool,
    rock_ridge: bool,
    udf: bool,
    level: Level,
    boot_bios: Option<String>,
    boot_efi: Option<String>,
    boot_load_size: Option<u16>,
    boot_info_table: bool,
    system_area: Option<PathBuf>,
    hybrid: Option<Hybrid>,
    mbr_code: Option<PathBuf>,
    timestamp: Option<i64>,
    no_verify: bool,
    force: bool,
}

fn build(a: &BuildArgs) -> Result<()> {
    if !a.dir.is_dir() {
        bail!("{} não é uma pasta", a.dir.display());
    }
    if a.output.exists() && !a.force {
        bail!(
            "{} já existe (use --force para sobrescrever)",
            a.output.display()
        );
    }
    // A saída não pode estar dentro da origem: ela se incluiria na própria imagem.
    let src = a.dir.canonicalize()?;
    let out_dir = a
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if out_dir.canonicalize()?.starts_with(&src) {
        bail!("o arquivo de saída está dentro da pasta de origem; escolha outro destino");
    }

    let timestamp = a
        .timestamp
        .or_else(|| {
            std::env::var("SOURCE_DATE_EPOCH")
                .ok()
                .and_then(|v| v.trim().parse().ok())
        })
        .map(DateTime::from_unix);
    let system_area = a
        .system_area
        .as_ref()
        .map(|p| fs::read(p).with_context(|| format!("não foi possível ler {}", p.display())))
        .transpose()?;
    let hybrid = a
        .hybrid
        .map(|mode| -> Result<HybridOptions> {
            let mbr_code = match &a.mbr_code {
                Some(p) => MbrCode::Custom(
                    fs::read(p).with_context(|| format!("não foi possível ler {}", p.display()))?,
                ),
                None if a.boot_bios.is_some() && a.boot_info_table => MbrCode::Isolinux,
                None => MbrCode::None,
            };
            Ok(HybridOptions {
                mode: match mode {
                    Hybrid::Mbr => HybridMode::Mbr,
                    Hybrid::Gpt => HybridMode::Gpt,
                },
                mbr_code,
            })
        })
        .transpose()?;
    let mut builder = IsoBuilder::new(BuildOptions {
        volume_id: a.volume_id.clone(),
        joliet: !a.no_joliet,
        rock_ridge: a.rock_ridge,
        udf: a.udf,
        level: match a.level {
            Level::L1 => IsoLevel::L1,
            Level::L2 => IsoLevel::L2,
            Level::L3 => IsoLevel::L3,
        },
        timestamp,
        system_area,
        hybrid,
        ..BuildOptions::default()
    });
    let warnings = builder.add_dir_from_disk(&a.dir, "")?;
    for w in &warnings {
        eprintln!("aviso: {w}");
    }

    let mut boot = Vec::new();
    if let Some(path) = &a.boot_bios {
        boot.push(BootImage {
            path: path.clone(),
            platform: Platform::X86,
            load_size: a.boot_load_size,
            boot_info_table: a.boot_info_table,
            grub2_boot_info: false,
        });
    }
    if let Some(path) = &a.boot_efi {
        boot.push(BootImage {
            path: path.clone(),
            platform: Platform::Efi,
            load_size: None,
            boot_info_table: false,
            grub2_boot_info: false,
        });
    }
    builder.set_boot(boot);

    let total = builder.volume_size_bytes()?;
    eprintln!("Criando {} ({})", a.output.display(), human(total));
    let tty = io::stderr().is_terminal();
    let mut last_pct = u64::MAX;
    builder
        .write_file(&a.output, !a.no_verify, &mut |done, total| {
            let pct = done * 100 / total.max(1);
            if tty && pct != last_pct {
                last_pct = pct;
                eprint!("\r  {pct:>3}%");
            }
            true
        })
        .with_context(|| format!("falha ao criar {}", a.output.display()))?;
    if tty {
        eprintln!("\r  100%");
    }
    eprintln!(
        "Pronto{}.",
        if a.no_verify {
            ""
        } else {
            " (imagem verificada)"
        }
    );
    Ok(())
}

struct EditArgs {
    iso: PathBuf,
    output: Option<PathBuf>,
    in_place: bool,
    rm: Vec<String>,
    mv: Vec<String>,
    mkdir: Vec<String>,
    add: Vec<String>,
    add_dir: Vec<String>,
    label: Option<String>,
    drop_rock_ridge: bool,
    dry_run: bool,
    no_verify: bool,
    force: bool,
}

fn edit(a: &EditArgs) -> Result<()> {
    let out = match (&a.output, a.in_place) {
        (Some(o), _) => o.clone(),
        (None, true) => a.iso.clone(),
        (None, false) => bail!("informe -o ARQUIVO (grava uma cópia) ou --in-place"),
    };
    if !a.in_place && !a.dry_run && out.exists() && !a.force {
        bail!(
            "{} já existe (use --force para sobrescrever)",
            out.display()
        );
    }
    if a.rm.is_empty()
        && a.mv.is_empty()
        && a.mkdir.is_empty()
        && a.add.is_empty()
        && a.add_dir.is_empty()
        && a.label.is_none()
    {
        bail!("nada a fazer: use --add, --add-dir, --rm, --mv, --mkdir ou --label");
    }

    let mut ed = IsoEditor::open(
        &a.iso,
        EditOptions {
            drop_rock_ridge: a.drop_rock_ridge,
        },
    )
    .with_context(|| format!("não foi possível abrir {} para edição", a.iso.display()))?;

    // Ordem fixa: remover, mover, criar pastas, adicionar.
    for p in &a.rm {
        if !ed.remove(p)? {
            bail!("--rm: {p} não existe na ISO");
        }
        eprintln!("remove  {p}");
    }
    for pair in a.mv.chunks_exact(2) {
        ed.rename(&pair[0], &pair[1])
            .with_context(|| format!("--mv {} {}", pair[0], pair[1]))?;
        eprintln!("move    {} -> {}", pair[0], pair[1]);
    }
    for p in &a.mkdir {
        ed.add_dir(p)?;
        eprintln!("pasta   {p}");
    }
    for pair in a.add.chunks_exact(2) {
        let (src, dest) = (Path::new(&pair[0]), pair[1].as_str());
        if !src.is_file() {
            bail!("--add: {} não é um arquivo", src.display());
        }
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("nome inválido: {}", src.display()))?;
        let target = if dest.is_empty() || dest.ends_with('/') || ed.is_dir(dest) {
            format!("{}/{name}", dest.trim_end_matches('/'))
        } else {
            dest.to_string()
        };
        let replaced = ed.exists(&target);
        ed.add_file(&target, Source::path(src))?;
        eprintln!("{} {target}", if replaced { "troca  " } else { "adiciona" });
    }
    for pair in a.add_dir.chunks_exact(2) {
        let src = Path::new(&pair[0]);
        if !src.is_dir() {
            bail!("--add-dir: {} não é uma pasta", src.display());
        }
        for w in ed.add_dir_from_disk(src, &pair[1])? {
            eprintln!("aviso: {w}");
        }
        eprintln!("adiciona pasta {} em {}", src.display(), pair[1]);
    }
    if let Some(l) = &a.label {
        ed.options_mut().volume_id.clone_from(l);
    }

    let total = ed.size_bytes()?;
    for w in ed.warnings() {
        eprintln!("aviso: {w}");
    }
    eprintln!("Resultado: {} ({})", out.display(), human(total));
    if a.dry_run {
        eprintln!("(simulação: nada foi gravado)");
        return Ok(());
    }
    let tty = io::stderr().is_terminal();
    let mut last_pct = u64::MAX;
    let warnings = ed
        .save(&out, !a.no_verify, &mut |done, total| {
            let pct = done * 100 / total.max(1);
            if tty && pct != last_pct {
                last_pct = pct;
                eprint!("\r  {pct:>3}%");
            }
            true
        })
        .with_context(|| format!("falha ao gravar {}", out.display()))?;
    if tty {
        eprintln!("\r  100%");
    }
    for w in warnings.iter().skip(ed.warnings().len()) {
        eprintln!("aviso: {w}");
    }
    eprintln!(
        "Pronto{}.",
        if a.no_verify {
            ""
        } else {
            " (imagem verificada)"
        }
    );
    Ok(())
}

fn yes_no(b: bool) -> &'static str {
    if b { "sim" } else { "não" }
}

fn boot_info(path: &Path, names: Ns) -> Result<()> {
    let mut iso = open(path, names)?;
    let boot: BootInfo = iso.boot_info()?;

    outln!("Boot BIOS:     {}", yes_no(boot.bios_bootable()));
    outln!("Boot UEFI:     {}", yes_no(boot.uefi_bootable()));
    outln!("Híbrida (USB): {}", yes_no(boot.is_hybrid()));

    outln!();
    match (&boot.el_torito, &boot.el_torito_error) {
        (Some(c), _) => {
            let ok = if c.checksum_ok {
                "checksum ok"
            } else {
                "CHECKSUM INVÁLIDO"
            };
            outln!(
                "El Torito (catálogo no setor {}, {}, {ok})",
                c.catalog_lba,
                c.validation_platform
            );
            if !c.validation_id.is_empty() {
                outln!("  criado por: {:?}", c.validation_id);
            }
            for (i, e) in c.entries.iter().enumerate() {
                let mut line = format!("  #{} {}: {}", i + 1, e.platform, e.media);
                if !e.bootable {
                    line.push_str(", NÃO inicializável");
                }
                outln!("{line}");
                let seg = if e.load_segment == 0 {
                    0x07c0
                } else {
                    e.load_segment
                };
                outln!(
                    "      imagem: setor {} ({}), carrega {} setor(es) de 512 B em 0x{seg:04X}",
                    e.load_lba,
                    e.path
                        .as_deref()
                        .unwrap_or("arquivo não localizado na árvore"),
                    e.sector_count
                );
                if !e.section_id.is_empty() {
                    outln!("      seção: {:?}", e.section_id);
                }
            }
            for w in &c.warnings {
                outln!("  aviso: {w}");
            }
        }
        (None, Some(why)) => outln!("El Torito: presente, mas ilegível ({why})"),
        (None, None) => outln!("El Torito: não"),
    }

    outln!();
    let h = &boot.hybrid;
    outln!(
        "Área de sistema (32 KiB iniciais): {}",
        if h.system_area_used {
            "com dados"
        } else {
            "vazia"
        }
    );
    match &h.mbr {
        Some(m) => {
            let code = if m.bootcode_present {
                "com código de boot"
            } else {
                "sem código de boot"
            };
            outln!("MBR: sim ({code})");
            for p in &m.partitions {
                let kind = mbr_type_name(p.kind).map_or(String::new(), |n| format!(" {n}"));
                outln!(
                    "  {}{} tipo 0x{:02X}{kind}: setores {}..{} ({})",
                    p.index,
                    if p.active { "*" } else { " " },
                    p.kind,
                    p.start_lba,
                    u64::from(p.start_lba) + u64::from(p.sector_count) - 1,
                    human(u64::from(p.sector_count) * 512)
                );
            }
        }
        None => outln!("MBR: não"),
    }
    match &h.gpt {
        Some(g) => {
            outln!(
                "GPT: sim (disco {}, CRC {})",
                g.disk_guid,
                if g.crc_ok { "ok" } else { "INVÁLIDO" }
            );
            for (i, p) in g.partitions.iter().enumerate() {
                outln!(
                    "  {}: {} setores {}..{} {}",
                    i + 1,
                    p.type_name.unwrap_or(&p.type_guid),
                    p.first_lba,
                    p.last_lba,
                    if p.name.is_empty() {
                        String::new()
                    } else {
                        format!("{:?}", p.name)
                    }
                );
            }
        }
        None => outln!("GPT: não"),
    }
    Ok(())
}

fn print_entry(path: &str, e: &Entry, long: bool) {
    let shown = if e.is_dir {
        format!("{path}/")
    } else {
        path.to_string()
    };
    if long {
        let date = e.modified.map_or_else(
            || "                   ".to_string(),
            |d| {
                let s = d.to_string();
                s[..19].to_string()
            },
        );
        let kind = if e.is_dir {
            'd'
        } else if e.is_symlink {
            'l'
        } else {
            '-'
        };
        let perms = e
            .posix
            .as_ref()
            .and_then(|p| p.mode)
            .map_or_else(|| "    ".to_string(), |m| format!("{:04o}", m & 0o7777));
        let link = e
            .posix
            .as_ref()
            .and_then(|p| p.symlink.as_deref())
            .map_or_else(String::new, |t| format!(" -> {t}"));
        outln!(
            "{kind}{perms} {:>12} {date} {shown}{link}",
            if e.is_dir {
                String::new()
            } else {
                e.size.to_string()
            }
        );
    } else {
        outln!("{shown}");
    }
}

fn ls(path: &Path, dir: &str, long: bool, recursive: bool, names: Ns) -> Result<()> {
    let mut iso = open(path, names)?;
    let target = iso.lookup(dir)?;
    if !target.is_dir {
        print_entry(dir.trim_start_matches('/'), &target, long);
        return Ok(());
    }
    iso.walk(&target, &mut |p, e| {
        print_entry(p, e, long);
        Ok(recursive)
    })?;
    Ok(())
}

fn cat(path: &Path, file: &str, names: Ns) -> Result<()> {
    let mut iso = open(path, names)?;
    let entry = iso.lookup(file)?;
    let mut r = iso.open_file(&entry)?;
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    let done = io::copy(&mut r, &mut out)
        .map(|_| ())
        .and_then(|()| out.flush());
    match done {
        // Quem lê fechou o pipe (ex.: `| head`): não é erro.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}

/// Nome de componente seguro para criar no disco (evita `..`, `/`, etc.).
fn is_safe_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && !(cfg!(windows) && name.contains([':', '*', '?', '"', '<', '>', '|']))
}

fn extract(iso_path: &Path, target: &str, out: &Path, verbose: bool, names: Ns) -> Result<()> {
    let mut iso = open(iso_path, names)?;
    let entry = iso.lookup(target)?;
    fs::create_dir_all(out).with_context(|| format!("não foi possível criar {}", out.display()))?;

    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut skipped = 0u64;

    if entry.is_dir {
        // Raiz extrai o conteúdo direto; outro diretório vira uma subpasta.
        let base = if entry.name.is_empty() {
            out.to_path_buf()
        } else if is_safe_component(&entry.name) {
            out.join(&entry.name)
        } else {
            bail!("nome de diretório inseguro: {:?}", entry.name);
        };
        fs::create_dir_all(&base)?;
        let mut work: Vec<(PathBuf, Entry)> = Vec::new();
        iso.walk(&entry, &mut |p, e| {
            let comps: Vec<&str> = p.split('/').collect();
            if !comps.iter().all(|c| is_safe_component(c)) {
                eprintln!("aviso: ignorando nome inseguro: {p:?}");
                skipped += 1;
                return Ok(false);
            }
            let mut dest = base.clone();
            dest.extend(&comps);
            work.push((dest, e.clone()));
            Ok(true)
        })?;
        for (dest, e) in work {
            if e.is_dir {
                fs::create_dir_all(&dest)?;
            } else if e.is_symlink {
                eprintln!("aviso: link simbólico ignorado: {}", dest.display());
                skipped += 1;
            } else {
                bytes += write_file(&mut iso, &e, &dest, verbose)?;
                files += 1;
            }
        }
    } else {
        if !is_safe_component(&entry.name) {
            bail!("nome de arquivo inseguro: {:?}", entry.name);
        }
        bytes += write_file(&mut iso, &entry, &out.join(&entry.name), verbose)?;
        files += 1;
    }
    eprintln!(
        "{files} arquivo(s), {} extraídos para {}",
        human(bytes),
        out.display()
    );
    if skipped > 0 {
        eprintln!("{skipped} item(ns) ignorado(s) por nome inseguro");
    }
    Ok(())
}

fn write_file(
    iso: &mut Iso<BufReader<File>>,
    e: &Entry,
    dest: &Path,
    verbose: bool,
) -> Result<u64> {
    if verbose {
        eprintln!("{}", dest.display());
    }
    let mut r = iso.open_file(e)?;
    let f =
        File::create(dest).with_context(|| format!("não foi possível criar {}", dest.display()))?;
    let mut w = BufWriter::with_capacity(256 * 1024, f);
    let n = io::copy(&mut r, &mut w).with_context(|| format!("falha ao extrair {}", e.name))?;
    w.flush()?;
    Ok(n)
}
