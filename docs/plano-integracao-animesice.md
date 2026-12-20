# Plano de integração do reconcile-rs no AnimesIce

Documento de execução para delegar a integração ao backend NestJS. Este plano não altera o `animesice-back`.

## Referências e estado confirmado

- Framework publicado: <https://github.com/iarley0/reconcile-rs>, commit base `46da135`.
- O fluxo atual é `WatchtowerScheduler.dailyTasks` → job `BACKFILL_ANILIST` → `WorkerService.handleBackfillAnilist` → `ScheduleSync.backfillAnilistPage`.
- `ScheduleSync` consulta o AniList por título, recebe apenas o primeiro resultado (`searchMedia`), calcula uma similaridade local e atualiza `Anime` com SQL parametrizado. O job é opt-in por `WT_BACKFILL_ENABLED=true`.
- `Anime` já tem `anilistId` e `malId` únicos. `AnimeSource` representa provedores de streaming/extração (`sourceId`, `externalKey`, áudio e URL); não deve ser usado para IDs AniList, MAL ou TMDB.
- `scraper-rust` é um pacote Cargo independente. O Docker compila somente os binários desse diretório. Não há dependência nem chamada ao `reconcile-rs`.
- `reconcile-store` fornece `InMemoryStore`; não existe adaptador PostgreSQL no framework. O core não deve ganhar dependências de I/O.

## Decisão de integração

Manter AniList, MAL, TMDB, Prisma e o agendamento no NestJS. Chamar a biblioteca Rust por um executável local de protocolo JSON em lote, construído junto com `scraper-rust`. O executável normaliza os DTOs, carrega no `InMemoryStore` os candidatos e vínculos enviados para a página atual, executa `Reconciler` e retorna decisões e evidências. O NestJS continua responsável por transações e persistência.

Adicionar o framework como submódulo Git em `scraper-rust/vendor/reconcile-rs`, preso a um commit revisado. Declarar dependências Cargo locais para `reconcile-core`, `reconcile-matchers` e `reconcile-store`. O Dockerfile já copia `scraper-rust/` inteiro; atualizar os checkouts de CI para obter submódulos. Não usar caminhos absolutos de máquina nem depender de publicação no crates.io.

O protocolo deve aceitar uma página inteira por execução, emitir somente um JSON de resultado em `stdout` e deixar logs em `stderr`. Isso evita criar um processo por anime. DTOs versionados devem transportar `animeId`, aliases, ano, estúdio, formato, contagem de episódios, IDs de cada fonte e os candidatos de cada anime.

## Fases de implementação

### 1. Ligar o código Rust ao build do backend

- Adicionar o submódulo no commit público pinado e dependências de caminho em `scraper-rust/Cargo.toml`.
- Criar o binário `anime-reconciler` com leitura de uma requisição JSON e resposta JSON em lote.
- Configurar `actions/checkout` com submódulos nos workflows que compilam o Rust ou constroem o Docker.
- Incluir o binário na imagem de produção e definir um caminho padrão configurável, seguindo os padrões de execução de binários já usados pelo backend.
- Testar entrada inválida, versão de protocolo desconhecida, saída JSON, timeout e falha do processo. Nunca aceitar uma resposta truncada como match.

**Aceite:** `cargo check --locked --bins` e o build Docker produzem os três binários; o NestJS consegue invocar o novo binário por uma interface mockável, sem rede ou banco nos testes unitários.

### 2. Persistir identidades de metadados sem misturar com fontes de vídeo

- Adicionar um modelo Prisma próprio para IDs externos, ligado ao `Anime` canônico. Campos mínimos: provider (`ANILIST`, `MAL`, `TMDB`), external ID, relação (`EXACT` ou `PART_OF`), temporada opcional e payload normalizado necessário à explicação do match.
- Impor unicidade de `(provider, externalId)` e índices para busca por Anime e pelos blocking keys usados pelo matcher.
- Criar migração aditiva e idempotente que copie `Anime.anilistId` e `Anime.malId` para o novo modelo. Manter as colunas legadas e dual-write durante a transição.
- Representar um Anime existente como a entidade canônica. O `CanonicalId` temporário do reconciler só identifica os candidatos dentro de uma requisição; o NestJS traduz a decisão para o `Anime.id` recebido. Não gravar esse ID temporário como chave persistente.
- Usar `AnimeSource` somente para fontes de streaming.

**Aceite:** migração preserva os IDs existentes; restrições bloqueiam dois Animes com o mesmo ID do provedor; executar a migração e a sincronização duas vezes não duplica vínculos nem altera IDs.

### 3. Substituir o match local do backfill por decisões explicáveis

- Estender `AniListClient` para retornar até 10 candidatos e solicitar `idMal` junto aos campos já utilizados.
- Criar um adapter NestJS para o protocolo JSON do binário e chamar uma vez por página do Watchtower.
- Construir `SourceRecord<AnimeMetadata>` com título principal e alternativos, ano, estúdio, formato, episódios e chaves MAL/AniList/TMDB conhecidas.
- No Rust, usar primeiro vínculos conhecidos; depois blocking keys e `WeightedMatcher` com título, ano, estúdio e formato. Configurar e documentar thresholds e margem mínima; rejeitar scores fora de `[0, 1]`.
- De-duplicar IDs externos antes de inserir candidatos no store em memória. Cada `animeId` recebido precisa continuar associado ao candidato local que o originou.
- `AutoMatch`: persistir IDs e metadados permitidos em transação, preservando a guarda contra IDs AniList já ligados a outro Anime.
- `NeedsReview`: persistir candidatos, scores e breakdowns em uma fila de revisão, sem escrever o vínculo automaticamente.
- `Reject`: deixar o Anime sem novo vínculo. Este backfill não deve criar, fundir ou apagar Animes automaticamente.

**Aceite:** os testes cobrem match por ID conhecido, match por título/ano/estúdio, empate ambíguo, score abaixo do threshold, chave externa conflitante e ausência de candidatos. Rodar o mesmo lote duas vezes é idempotente.

### 4. Registrar `PartOf` e disponibilizar a fila de revisão

- Para uma temporada MAL que faça parte de uma série TMDB, salvar a identidade MAL com `PART_OF` e `season`; não substituir essa relação por `EXACT` nem criar uma segunda entidade canônica.
- Adicionar uma tabela de revisão com status pendente e evidência JSON; manter únicos os IDs externos já aceitos.
- Disponibilizar leitura e decisão manual somente em rotas administrativas protegidas pelos guards/roles existentes. A aprovação deve revalidar unicidade e gravar o vínculo numa transação.
- Evitar adicionar UI no primeiro corte; o endpoint administrativo e os dados persistidos são o contrato para uma futura tela.

**Aceite:** teste de integração demonstra duas temporadas MAL ligadas ao mesmo Anime/TMDB e conserva os números de temporada. Uma decisão manual concorrente ou conflitante retorna erro sem sobrescrever vínculo existente.

### 5. Rollout e verificação

- Manter o backfill opt-in existente. Adicionar modo dry-run/shadow que calcula decisões e logs sem escrever metadados nem criar vínculos/revisões.
- Comparar decisões do matcher atual e do framework numa amostra limitada; revisar falsos positivos antes de habilitar escrita.
- Habilitar por provedor e por lote; preservar o comportamento anterior enquanto o novo caminho estiver desligado.
- Não executar migração contra produção nem fazer backfill de produção durante a implementação.

**Aceite final:** lint, Prettier, TypeScript, testes unitários, testes de integração com PostgreSQL local e `npm run build` passam; `cargo fmt`, Clippy, testes/doctests do workspace e build Docker passam. Um teste ponta a ponta com fixtures comprova os quatro casos: known link, similaridade, `PartOf` e revisão ambígua.

## Arquivos/caminhos que o agente deve avaliar

- `animesice-back/src/watchtower/schedule-sync.service.ts`
- `animesice-back/src/watchtower/watchtower.scheduler.ts`
- `animesice-back/src/watchtower/worker.service.ts`
- `animesice-back/src/watchtower/anilist-client.service.ts`
- `animesice-back/src/watchtower/watchtower.module.ts`
- `animesice-back/src/watchtower/watchtower.types.ts`
- `animesice-back/prisma/schema.prisma` e uma migração nova
- `animesice-back/scraper-rust/Cargo.toml`, binários Rust e `Cargo.lock`
- `animesice-back/Dockerfile`, `docker-compose*.yml` e workflows que fazem checkout/build
- testes de `ScheduleSync`, `WorkerService`, protocolo do adapter e migração/constraints

O agente deve conferir o `git status` dos repositórios aninhados antes de editar, não modificar `.serena/`, não ler ou registrar `.env`, e nunca apontar comandos Prisma para o `DATABASE_URL` de produção.

## Fora do primeiro corte

- Clientes HTTP dentro de `reconcile-rs`.
- Integração direta Rust/Node por FFI/N-API.
- Atualizar títulos, anos ou estúdios de forma automática quando o vínculo estiver em revisão.
- Fundir ou apagar registros `Anime` automaticamente.
- Fazer release crates.io ou publicação de imagens/deploy.
