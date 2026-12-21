#!/usr/bin/env bash
# Gera o .deb e testa em todos os sistemas-alvo. É o ÚNICO jeito de gerar o pacote.
#
#   ./gerar-deb.sh
#
# Compila sempre em Ubuntu 24.04 (a glibc mais antiga entre os alvos), instala o pacote em
# containers limpos de cada alvo e só então o coloca em dist/. Se algo falhar, dist/ não muda.
# Se archive.ubuntu.com não responder:
#   UBUNTU_MIRROR=http://br.archive.ubuntu.com/ubuntu/ ./gerar-deb.sh
#
# Este arquivo e os de empacotamento/ (menos projeto.conf e a documentação) são iguais no
# Super AloLinux e no Super RDP: ao mudar em um, copie para o outro.
set -euo pipefail
cd "$(dirname "$0")"
umask 022

ALVOS=(
  ubuntu:24.04
  ubuntu:26.04
  linuxmintd/mint22.3-amd64
  debian:trixie
  debian:testing
)

. empacotamento/projeto.conf
VERSAO=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
DEB="${NOME}_${VERSAO}_amd64.deb"
IMAGEM="$NOME-deb"
MIRROR=${UBUNTU_MIRROR:-}

mkdir -p dist
NOVO=$(mktemp -d "$PWD/dist/.novo-XXXXXX")
trap 'rm -rf "$NOVO"' EXIT

echo "== $NOME $VERSAO: preparando o ambiente de build (Ubuntu 24.04)"
docker build -q -t "$IMAGEM" --build-arg PACOTES="$PACOTES_BUILD" \
  --build-arg UBUNTU_MIRROR="$MIRROR" empacotamento >/dev/null

echo "== compilando e montando o pacote"
# O projeto entra somente para leitura; target/ e o cache do cargo ficam em volumes próprios,
# para nunca misturar binários compilados no computador (outra glibc).
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e MANTENEDOR="$MANTENEDOR" \
  -v "$PWD:/projeto:ro" -v "$NOVO:/saida" \
  -v "$NOME-deb-alvo:/alvo" -v "$NOME-deb-cargo:/cargo" \
  "$IMAGEM" bash /projeto/empacotamento/montar.sh

falhas=()
for alvo in "${ALVOS[@]}"; do
  echo "== testando em $alvo"
  if docker run --rm -e UBUNTU_MIRROR="$MIRROR" -e MANTENEDOR="$MANTENEDOR" -e VERSAO="$VERSAO" \
      -v "$NOVO/$DEB:/pkg.deb:ro" -v "$PWD/empacotamento:/empacotamento:ro" \
      "$alvo" bash /empacotamento/testar.sh >"$NOVO/teste.log" 2>&1; then
    echo "   ok"
  else
    echo "   FALHOU:"
    tail -n 25 "$NOVO/teste.log"
    falhas+=("$alvo")
  fi
done

if [ ${#falhas[@]} -gt 0 ]; then
  echo
  echo "Pacote REPROVADO em: ${falhas[*]}. Nada foi alterado em dist/." >&2
  exit 1
fi

# dist/ fica só com o pacote aprovado agora; os anteriores vão para dist/antigos/.
mkdir -p dist/antigos
for antigo in dist/*.deb; do
  [ -e "$antigo" ] && mv -f "$antigo" dist/antigos/
done
mv "$NOVO/$DEB" "dist/$DEB"

echo
echo "Pacote aprovado nos ${#ALVOS[@]} sistemas: $PWD/dist/$DEB"
echo "sha256: $(sha256sum "dist/$DEB" | cut -c1-16)…"
echo "Para instalar (na pasta onde estiver o arquivo): sudo apt install ./$DEB"
