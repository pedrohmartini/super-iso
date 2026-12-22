# Changelog

Versionamento [SemVer](https://semver.org/lang/pt-BR/) com `0.`: **MINOR** para funcionalidade
nova, **PATCH** para correção. A versão fica no `Cargo.toml`; cada release ganha a tag
`vX.Y.Z` (veja `empacotamento/bump-versao.sh`).

## [Não lançado]

## [0.2.0] — 2026-12-21

- Comando `edit`: adiciona, remove, move e substitui arquivos de uma ISO existente
  (ISO9660/Joliet/Rock Ridge), mantendo o boot BIOS/UEFI e o MBR/GPT híbrido. Recusa ISOs
  com UDF 2.50+ (partição de metadados/VAT).
- Escrita de UDF 1.02 ("UDF bridge"): `build --udf` e `edit` de ISOs do Windows, com arquivos
  acima de 4 GiB em várias extensões.
- Rock Ridge: leitura (nomes longos, permissões, dono, links simbólicos, diretórios
  movidos) e gravação, inclusive com `superiso build --rock-ridge` a partir de uma pasta.
- `build --hybrid mbr|gpt`: gera o MBR ou o GPT híbrido (com cópia de reserva) para a ISO
  iniciar em BIOS e UEFI quando gravada num pendrive; `--mbr-code` troca o código de boot.
- `ls -l` mostra permissões e destino dos links; `--names rockridge`.
- `cat` não mostra mais "Broken pipe" ao ser usado com `| head`.

## [0.1.0] — 2026-12-20

- Leitura de ISO9660, Joliet e UDF, com informações de boot (El Torito, MBR/GPT híbrido).
- Comandos `info`, `boot-info`, `ls`, `extract` e `cat`.
- Comando `build`: cria ISO9660 + Joliet com boot BIOS/UEFI, gravação atômica e verificação.
