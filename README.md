# SuperISO

Editor e criador de imagens ISO escrito em Rust, para Linux e Windows.

Nasceu de uma frustração comum: editores que fecham no meio de uma alteração e
corrompem ou perdem o trabalho. O princípio do SuperISO é **nunca modificar a
ISO original no lugar**: as edições acontecem numa árvore virtual e o resultado
é gravado num arquivo temporário, verificado e só então renomeado.

> Estado: em desenvolvimento inicial. Hoje só **lê** imagens (ISO9660, Joliet e UDF).

## Recursos

| Recurso | Estado |
|---|---|
| Leitura ISO9660 + Joliet | ✅ |
| Detecção de El Torito (boot) e UDF | ✅ |
| `boot-info`: entradas BIOS/UEFI do El Torito e MBR/GPT híbrido | ✅ |
| Leitura de UDF 1.02–2.01 (ISOs do Windows, "UDF bridge") | ✅ |
| UDF 2.50+ (partição de metadados) e VAT | ⬜ (erro claro ao encontrar) |
| Rock Ridge | ⬜ |
| Gravação / edição (adicionar, remover, renomear) | ⬜ |
| Preservar boot BIOS/UEFI ao editar | ⬜ |
| Interface gráfica (GTK4 no Linux, Slint no Windows) | ⬜ |

## Uso

```
superiso info  imagem.iso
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
