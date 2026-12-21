# Changelog

Versionamento [SemVer](https://semver.org/lang/pt-BR/) com `0.`: **MINOR** para funcionalidade
nova, **PATCH** para correção. A versão fica no `Cargo.toml`; cada release ganha a tag
`vX.Y.Z` (veja `empacotamento/bump-versao.sh`).

## [Não lançado]

- Comando `edit`: adiciona, remove, move e substitui arquivos de uma ISO existente
  (ISO9660/Joliet), mantendo o boot BIOS/UEFI e o MBR/GPT híbrido. Recusa ISOs com UDF ou
  Rock Ridge (`--drop-rock-ridge` aceita perder o Rock Ridge).
- `cat` não mostra mais "Broken pipe" ao ser usado com `| head`.

## [0.1.0] — 2026-12-20

- Leitura de ISO9660, Joliet e UDF, com informações de boot (El Torito, MBR/GPT híbrido).
- Comandos `info`, `boot-info`, `ls`, `extract` e `cat`.
- Comando `build`: cria ISO9660 + Joliet com boot BIOS/UEFI, gravação atômica e verificação.
