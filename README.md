# SuperISO

Editor e criador de imagens ISO escrito em Rust, para Linux e Windows.

Nasceu de uma frustração comum: editores que fecham no meio de uma alteração e
corrompem ou perdem o trabalho. O princípio do SuperISO é **nunca modificar a
ISO original no lugar**: as edições acontecem numa árvore virtual e o resultado
é gravado num arquivo temporário, verificado e só então renomeado.

> Estado: em desenvolvimento inicial. Hoje só **lê** imagens.

## Recursos

| Recurso | Estado |
|---|---|
| Leitura ISO9660 + Joliet | ✅ |
| Detecção de El Torito (boot) e UDF | ✅ |
| Leitura de UDF (ISOs do Windows) | 🚧 em andamento |
| Rock Ridge | ⬜ |
| Gravação / edição (adicionar, remover, renomear) | ⬜ |
| Preservar boot BIOS/UEFI ao editar | ⬜ |
| Interface gráfica (GTK4 no Linux, Slint no Windows) | ⬜ |

## Uso

```
superiso info  imagem.iso
superiso ls    imagem.iso /sources -lR
superiso extract imagem.iso /sources -o saida/
superiso cat   imagem.iso /README.TXT
```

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

[MIT](LICENSE)
