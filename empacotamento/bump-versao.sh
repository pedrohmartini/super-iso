#!/usr/bin/env bash
# Uso: empacotamento/bump-versao.sh X.Y.Z
# Atualiza a versão do workspace, o Cargo.lock e cria o commit e a tag vX.Y.Z (sem push).
# Este arquivo é igual no Super RDP, no Super AloLinux e na Confeitaria: ao mudar em um, copie
# para os outros.
set -euo pipefail
cd "$(dirname "$0")/.."

nova="${1:?uso: $0 X.Y.Z}"
[[ "$nova" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "versão inválida: $nova" >&2; exit 1; }
[[ -z "$(git status --porcelain)" ]] || { echo "há alterações não commitadas" >&2; exit 1; }
grep -q "^## \[$nova\]" CHANGELOG.md || { echo "adicione a seção [$nova] ao CHANGELOG.md antes" >&2; exit 1; }

sed -i "0,/^version = \".*\"/s//version = \"$nova\"/" Cargo.toml
# Offline primeiro; sem as dependências no cache do host (ex.: build só no Docker), usa a rede.
cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null
git commit -am "Versão $nova"
git tag -a "v$nova" -m "Versão $nova"
echo "Criada a tag v$nova. Publique com: git push && git push origin v$nova"
