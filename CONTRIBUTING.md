# Contribuindo

## Commits

Usamos [Conventional Commits](https://www.conventionalcommits.org/pt-br/v1.0.0/).
Formato da primeira linha (até 72 caracteres, modo imperativo, em inglês):

```
tipo(escopo): descrição curta
```

| Tipo | Quando usar |
|---|---|
| `feat` | nova funcionalidade |
| `fix` | correção de bug |
| `docs` | documentação |
| `test` | testes |
| `refactor` | mudança interna sem alterar comportamento |
| `perf` | ganho de desempenho |
| `build` / `ci` / `chore` | build, pipeline, manutenção |

Escopos usados: `core`, `iso9660`, `udf`, `cli`, `app`, `gui`, `deps`.

Exemplos:

```
feat(udf): parse File Entry and allocation descriptors
fix(iso9660): handle directory records that end a block
test(core): add corrupted-image robustness test
```

Um commit = uma mudança lógica, e o projeto deve compilar e passar nos testes em cada commit.

Para validar as mensagens localmente, ative o hook do repositório:

```
git config core.hooksPath .githooks
```

## Antes de abrir um PR

```
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

## Segurança do parser

Toda imagem é entrada **não confiável**: o código de leitura não pode entrar em
pânico (nada de `unwrap()`, indexação sem verificação ou alocações sem limite).
Dados inválidos viram `Error::Corrupt`.

## Licença

O projeto é distribuído sob a **GPL-3.0-or-later**. Ao contribuir, você concorda
que sua contribuição seja licenciada da mesma forma. Dependências devem ser
compatíveis com a GPLv3 (MIT, Apache-2.0, BSD, LGPL etc.).
