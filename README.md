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
| **Rock Ridge** (leitura e gravação: nomes longos, permissões, dono, links simbólicos) | ✅ |
| **Gravar UDF** 1.02 ("UDF bridge" das ISOs do Windows, arquivos > 4 GiB): `build --udf` | ✅ |
| Gerar MBR/GPT híbrido do zero (`build --hybrid mbr` ou `gpt`, com código de MBR do isolinux embutido) | ✅ |
| **Editar ISO existente** (`edit`: adicionar, remover, mover) em ISO9660/Joliet | ✅ |
| Preservar boot BIOS/UEFI e MBR/GPT híbrido ao editar | ✅ |
| Editar ISOs com Rock Ridge (Debian, Ubuntu, pfSense) sem perder nomes e permissões | ✅ |
| **Editar ISOs do Windows** (UDF): adicionar, remover, trocar arquivos mantendo o boot | ✅ |
| Interface gráfica (GTK4 no Linux, Slint no Windows) | ⬜ |

## Uso

```
superiso info  imagem.iso
superiso build pasta/ -o nova.iso --volume-id MEU_DISCO \
    --boot-bios boot/etfsboot.com --boot-efi efi/boot/efiboot.img
superiso boot-info imagem.iso
superiso edit  imagem.iso -o editada.iso \
    --add driver.sys sources/ --rm autorun.inf --mv leia.txt docs/leia.txt
superiso ls    imagem.iso /sources -lR
superiso extract imagem.iso /sources -o saida/
superiso cat   imagem.iso /README.TXT
```

Por padrão os nomes vêm do UDF (se existir), depois Joliet, depois ISO9660.
Use `--names primary|joliet|udf` para escolher.

### Editar uma ISO

`superiso edit` nunca altera a original: carrega a árvore, aplica as mudanças (na ordem
`--rm`, `--mv`, `--mkdir`, `--add`, `--add-dir`) e grava uma imagem nova, conferida antes
de aparecer. Use `-o ARQUIVO` para uma cópia ou `--in-place` para substituir a própria
ISO (só depois de a nova estar pronta e verificada). `--dry-run` mostra o resultado sem gravar.

O boot é preservado: as imagens El Torito (inclusive as que não aparecem em nenhuma pasta,
como a EFI das ISOs do Ubuntu) são copiadas, a "boot info table" do isolinux e a marca do
GRUB2 são atualizadas, e as partições do MBR/GPT híbrido (inclusive o GPT de reserva) são
ajustadas ao novo layout, para a ISO continuar funcionando gravada num pendrive.

O **Rock Ridge** (nomes longos, permissões, dono e links simbólicos das ISOs de Linux e BSD)
também é preservado, inclusive nos arquivos novos, que ganham as permissões padrão
(0644/0755). `--drop-rock-ridge` descarta o Rock Ridge de propósito.

**Limite atual:** ISOs com **UDF** (as do Windows) são recusadas, porque regravá-las sem o
UDF as deixaria inutilizáveis. A escrita de UDF é o próximo passo.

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
