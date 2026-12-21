#!/usr/bin/env bash
# Roda DENTRO do container de build (chamado por gerar-deb.sh): compila e grava o .deb em /saida.
set -euo pipefail
umask 022
cd /projeto
. empacotamento/projeto.conf
VERSAO=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

cargo build --release --locked "${CARGO_ARGS[@]}"

palco=$(mktemp -d)
pacote="$palco/pacote"
install -d -m 755 "$pacote/DEBIAN" "$palco/debian"
for binario in "${BINARIOS[@]}"; do
  install -D -m 755 "$CARGO_TARGET_DIR/release/$binario" "$pacote/usr/bin/$binario"
  strip --strip-unneeded "$pacote/usr/bin/$binario"
done
# Opcionais (programa só de linha de comando não tem atalho nem ícone).
if [ -n "${DESKTOP:-}" ]; then
  install -D -m 644 "$DESKTOP" "$pacote/usr/share/applications/$ID.desktop"
  install -D -m 644 "$ICONE" "$pacote/usr/share/icons/hicolor/scalable/apps/$ID.svg"
fi
# Opcionais: metainfo (lojas de aplicativos) e PNGs do ícone (a loja do GNOME só mostra o
# ícone de pacote local a partir deles).
if [ -n "${METAINFO:-}" ]; then
  install -D -m 644 "$METAINFO" "$pacote/usr/share/metainfo/$ID.metainfo.xml"
fi
for png in "${ICONES_PNG[@]:-}"; do
  [ -n "$png" ] || continue
  tam=$(basename "$(dirname "$(dirname "$png")")")
  install -D -m 644 "$png" "$pacote/usr/share/icons/hicolor/$tam/apps/$ID.png"
done
for doc in "${DOCS[@]}"; do
  install -D -m 644 "$doc" "$pacote/usr/share/doc/$NOME/$(basename "$doc")"
done

# Bibliotecas e versões mínimas, calculadas a partir dos binários (dpkg-shlibdeps exige um
# debian/control mínimo no diretório atual).
printf 'Source: %s\n\nPackage: %s\nArchitecture: amd64\n' "$NOME" "$NOME" > "$palco/debian/control"
bibliotecas=$(cd "$palco" && dpkg-shlibdeps -O "${BINARIOS[@]/#/-epacote/usr/bin/}" |
  sed -n 's/^shlibs:Depends=//p')
[ -n "$bibliotecas" ]
echo "bibliotecas: $bibliotecas"

{
  echo "Package: $NOME"
  echo "Version: $VERSAO"
  echo "Architecture: amd64"
  echo "Maintainer: $MANTENEDOR"
  echo "Installed-Size: $(du -sk "$pacote/usr" | cut -f1)"
  echo "Depends: $bibliotecas${DEPENDE_EXTRA:+, $DEPENDE_EXTRA}"
  [ -z "${RECOMENDA:-}" ] || echo "Recommends: $RECOMENDA"
  [ -z "${SUGERE:-}" ] || echo "Suggests: $SUGERE"
  echo "Section: ${SECAO:-net}"
  echo "Priority: optional"
  [ -z "${PAGINA:-}" ] || echo "Homepage: $PAGINA"
  echo "Description: $RESUMO"
  printf '%s\n' "$DESCRICAO" | sed 's/^/ /'
} > "$pacote/DEBIAN/control"

find "$pacote" -type d -exec chmod 755 {} +
dpkg-deb --root-owner-group --build "$pacote" "/saida/${NOME}_${VERSAO}_amd64.deb"
