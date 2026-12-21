# SuperISO

Editor e criador de imagens ISO escrito em Rust, para Linux e Windows.

Nasceu de uma frustração comum: editores que fecham no meio de uma alteração e
corrompem ou perdem o trabalho. O princípio do SuperISO é **nunca modificar a
ISO original no lugar**: as edições acontecem numa árvore virtual e o resultado
é gravado num arquivo temporário, verificado e só então renomeado.

> Estado: em desenvolvimento inicial. **Lê** ISO9660, Joliet e UDF e **cria** ISO9660/Joliet com boot.

## Recursos

| Recurso | Estado |
|---|---|
| Leitura ISO9660 + Joliet | ✅ |
| Detecção de El Torito (boot) e UDF | ✅ |
| `boot-info`: entradas BIOS/UEFI do El Torito e MBR/GPT híbrido | ✅ |
| Leitura de UDF 1.02–2.01 (ISOs do Windows, "UDF bridge") | ✅ |
| UDF 2.50+ (partição de metadados) e VAT | ⬜ (erro claro ao encontrar) |
| **Criar ISO** (`build`): ISO9660 + Joliet + El Torito BIOS/UEFI, arquivos > 4 GiB | ✅ |
| Gravação atômica com verificação (arquivo temporário → conferência → `rename`) | ✅ |
| Rock Ridge (leitura e gravação) | ⬜ |
| Gravar UDF ("UDF bridge" das ISOs do Windows) | ⬜ |
| Gerar MBR/GPT híbrido (hoje só aceita `--system-area` pronto) | ⬜ |
| Edição de ISO existente (adicionar, remover, renomear) | ⬜ |
| Preservar boot BIOS/UEFI ao editar | ⬜ |
| Interface gráfica (GTK4 no Linux, Slint no Windows) | ⬜ |

## Uso

```
superiso info  imagem.iso
superiso build pasta/ -o nova.iso --volume-id MEU_DISCO \
    --boot-bios boot/etfsboot.com --boot-efi efi/boot/efiboot.img
superiso boot-info imagem.iso
superiso ls    imagem.iso /sources -lR
superiso extract imagem.iso /sources -o saida/
superiso cat   imagem.iso /README.TXT
```

Por padrão os nomes vêm do UDF (se existir), depois Joliet, depois ISO9660.
Use `--names primary|joliet|udf` para escolher.

## Compilar

```
cargo build --release      # binário em target/release/superiso
cargo test
```

## Estrutura

- `crates/iso-core`: leitura (e futuramente escrita) de formatos de imagem, sem interface.
- `crates/superiso-cli`: o comando `superiso`.

## Contribuindo

Veja [CONTRIBUTING.md](CONTRIBUTING.md) (padrão de commits e verificações).

## Licença

[GPL-3.0-or-later](LICENSE): software livre; quem distribuir versões modificadas deve manter a mesma licença e disponibilizar o código.

## Pacote .deb

`./gerar-deb.sh` compila em Ubuntu 24.04 (Docker), instala o pacote em Ubuntu 24.04/26.04, Linux Mint 22 e Debian 13/testing, roda um teste de `superiso build` + `ls` em cada um e só então grava em `dist/`. Segue o mesmo padrão do Super AloLinux; a configuração fica em `empacotamento/projeto.conf` e as versões saem com `empacotamento/bump-versao.sh X.Y.Z`.
