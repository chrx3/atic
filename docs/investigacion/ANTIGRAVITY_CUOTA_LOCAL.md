# Antigravity: ¿expone la cuota de 5 horas en local? (CLI + language server)

Investigación de solo lectura (30-nov-2026, macOS arm64, `agy` 1.5.19).
Sin secretos en este informe: todo token/correo/id va como `<redactado>`.
No se modificó ninguna configuración ni credencial; los temporales fueron a `$TMPDIR`.

## 1. Resumen ejecutivo

- **No hay evidencia de ventana de 5 h en local.** Ni el CLI ni el método local
  `GetUserStatus` (el que usan monitores como Antigravity Quota Watcher) traen
  un campo de 5 horas: devuelven por modelo lo mismo que la nube
  (`remainingFraction` + `resetTime`), más créditos y tier.
- El binario `agy` sí contiene un tipo más rico, `QuotaSummaryBucket`, con campo
  `window` (`GetWindow`) y resto oneof (`RemainingAmount` | `RemainingFraction`),
  dentro del RPC `RetrieveUserQuotaSummary` (v1internal). Pero **no se pudo
  confirmar ningún valor de `window` de 5 h**: no hay identificadores
  `FiveHour`/`5h` en el binario y el IDE no estaba corriendo para consultarlo.
- **Recomendación para Atic: mantener `fetchAvailableModels` en la nube como
  fuente principal.** Funciona solo con el CLI (sin IDE abierto) y es lo que ya
  usa `apps/atic/src/quota/antigravity_usage.rs`. El path local
  (`GetUserStatus` / `RetrieveUserQuotaSummary` contra `127.0.0.1`) solo serviría
  como secundario cuando el IDE esté abierto, y hoy no aportaría la ventana de
  5 h. No prometer 5 h hasta observar un `window` de 5 h real.

## 2. Inventario local (solo nombres y estructura)

- CLI: `/Users/chrstsg/.local/bin/agy` (Mach-O arm64, ~230 MB, `agy --version` → `1.5.19`).
  Subcomandos: `acp`, `agent(s)`, `changelog`, `conversations`, `install`, `mcp`,
  `mic-serve`, `models`, `plugin(s)`, `remote-control`, `update`. **No hay
  subcomando de cuota.** `agy models` lista 10 modelos (solo nombres, sin
  números): 4× `gemini-4-hydrogen-*`, 3× `gemini-3.8-flash-*`,
  `claude-sonnet-4-6`, `claude-opus-4-6-thinking`, `gpt-oss-120b-medium`.
- IDE: **no instalado como .app** (`/Applications` solo trae Chrome) y
  **ningún `language_server*` corriendo**. El único proceso `agy` vivo es
  `agy --bg-updater --app_data_dir=antigravity-cli --gemini_dir=.gemini`
  (argumentos no sensibles). Conclusión: en esta máquina el path local del IDE
  **no es consultable ahora**; abajo queda documentado cómo hacerlo con el IDE abierto.
- Estado/config (claves, sin valores):
  - `~/.gemini/config/config.json`: `{plugins.swarm.enabled: bool}`.
  - `~/.gemini/config/mcp_config.json`: `{mcpServers.atic: {command, args[], disabled}}`.
  - `~/.gemini/antigravity-cli/settings.json`: `{trustedWorkspaces: [...]}`.
  - `~/.gemini/antigravity-cli/`: `conversations/*.db`, `brain/*/…`,
    `cache/{onboarding.json, conversation_metadata.json, default_project_id.txt, …}`,
    `daemon/`, `updater/update_status.json`, `crashes/` (vacío),
    `bin/agentapi` (script que ejecuta `agy agentapi`), `jetski_state.pbtxt`
    (claves `post_onboarding.completed_steps[]`, `installation_uuid`,
    `migrations{}`), `installation_id`, `last_check.timestamp`.
  - `~/Library/Application Support/antigravity/`: solo `credential-user-scope`
    (no leído). `~/.cache/antigravity/staging` existe.
  - Keychain (lo que ya usa Atic, `quota/os_keychain.rs`): servicio `gemini`,
    cuenta `antigravity` (a veces envuelto en `go-keyring-base64:` + BOM).
- Logs con menciones a cuota (`grep -ri quota|remainingFraction|resetTime`):
  solo el `CHANGELOG.md` del CLI y transcripciones de conversaciones
  (contenido de usuario, no estructura de cuota). Nada con forma de
  `quotaSummary` en disco.

## 3. Qué trae el binario (`strings agy`, solo identificadores)

RPC locales (Connect + gRPC, prefijo `exa.language_server_pb.LanguageServerService/`):

- `RetrieveUserQuotaSummary`, `GetUserStatus`, `GetModelStatuses`,
  `ClaimBankedQuotaReset`, `CheckDevToolsActivePort`, además de
  `RefreshMcpServers`, `GetUnleashData` (usado como sonda), etc.
- Upstream: `google.internal.cloud.code.v1internal.PredictionService/RetrieveUserQuota`
  y `/RetrieveUserQuotaSummary`; `google.gca.aicode.v1main.PredictionService/FetchQuotaStatus`;
  `cloudcode-pa.googleapis.com…`, `daily-cloudcode-pa.*.googleapis.com…`;
  paths `/v1internal:fetchAvailableModels`, `/v1internal:loadCodeAssist`.
- Tipos de cuota encontrados (getters Go, nombres de mensaje):
  - `QuotaSummaryGroup { GetBuckets, GetDisplayName, GetDescription }`.
  - `QuotaSummaryBucket { GetBucketId, GetDisplayName, GetDescription,
    GetDisabled, GetRemaining (oneof), GetRemainingAmount, GetRemainingFraction,
    GetResetTime, GetWindow }` (en `v1internal` y en `businessaicode.v1main`).
  - `RetrieveUserQuotaResponse.BucketInfo { GetRemainingFraction, GetResetTime
    (+ variante oneof RemainingAmount) }`, `TokenType`.
  - `codeium_common.QuotaInfo { GetRemainingFraction, GetResetTime }` por modelo
    (`ClientModelConfig`, `RemoteModelOption`, `ModelDetails`).
  - `FetchQuotaStatusResponse { GetBuckets, GetQuotaSummary, GetGroups,
    GetAvailableCredits, … }`,
    `FetchQuotaStatusResponse_BucketInfo { GetModel, GetQuotaType,
    GetRemainingFraction, GetResetTime }`, `QuotaType` (en strings solo aparece
    `QUOTA_TYPE_UNSPECIFIED`; resto de valores no recuperable por `strings`).
  - Caché y comparación interna: `retrieveUserQuotaSummaryCache`,
    `quotaSummaryResponseFromQuotaStatus`, `compareQuotaSummaryParity`,
    `shadowModeAICodeFetchQuotaStatus` (el CLI compara ambas fuentes por dentro).
  - TUI/CLI: `backend.mapQuotaSummary`, `store.quota_manager.go`
    (`TriggerQuotaRefresh`, `doRefreshQuota`), `model/quota_reset_card.go`,
    `printmode.quotaData/quotaRows/bucketJSON`, página «Models & Quota».
- Campo `window`: existe el getter y el tag
  `protobuf:"bytes,3|4,opt,name=window,proto3"`, pero **su tipo/valores no
  aparecen en texto plano** y no hay `FiveHour`/`five_hour`/`5h` en el binario.
  `remainingFraction`/`resetTime` aparecen como
  `fixed32,*,opt,name=remaining_fraction,json=remainingFraction,proto3(,oneof)` y
  `bytes,*,opt,name=reset_time,json=resetTime,proto3`.
- Búsqueda negativa: `GetUserStatus` **no** devuelve buckets con ventana; su
  forma la fija el proyecto open source de abajo (por modelo + créditos).

## 4. Servidor de lenguaje local: cómo hablarle (documentado, no ejecutado aquí)

Fuente: `wusimpl/AntigravityQuotaWatcher` (2,3 k ★, MIT) — `src/quotaService.ts`,
`src/processPortDetector.ts`, `src/unixProcessDetector.ts`,
`src/platformDetector.ts`, `src/types.ts`, `src/api/googleCloudCodeClient.ts`;
contrasta con lo visto en `strings` (`ANTIGRAVITY_LS_ADDRESS`, `X-Sidecar-Token`,
`GetUserStatus`, `GetUnleashData`, `localhost:5387`).

- **Qué proceso buscar** (IDE abierto): `language_server_macos` (macOS),
  `language_server_linux*` (Linux), `language_server_windows_x64.exe`
  (Windows). En Unix: `ps -ww -eo pid,ppid,args | grep "<nombre>" | grep -v grep`.
  Debe cumplir `isAntigravityProcess`: `--app_data_dir antigravity` o ruta con
  `/antigravity/`.
- **De dónde salen puerto y token**: de sus argumentos:
  `--extension_server_port=<n>` y `--csrf_token=<redactado>`.
  Variable `ANTIGRAVITY_LS_ADDRESS` (`host:port`, por defecto `localhost:5387`);
  `healthz` en `http://$ANTIGRAVITY_LS_ADDRESS/healthz`.
- **Puertos**: `lsof -Pan -p <pid> -i` (o `ss`/`netstat`) → puertos en
  `127.0.0.1` en `LISTEN`; se prueban uno a uno con `GetUnleashData`; el primero
  con HTTP 200 es el puerto Connect (HTTPS primero con `rejectUnauthorized:
  false`, fallback a HTTP si `EPROTO`/`wrong_version_number`).
- **Consulta de solo lectura** (la que usan los monitores):
  `POST http(s)://127.0.0.1:<puerto>/exa.language_server_pb.LanguageServerService/GetUserStatus`,
  cabeceras `Content-Type: application/json`, `Connect-Protocol-Version: 1`,
  `X-Codeium-Csrf-Token: <redactado>`, cuerpo
  `{metadata: {ideName: "antigravity", extensionName: "antigravity",
  ideVersion: "<versión>", locale: "en"}}`, timeout ~5 s.
- **Respuesta (estructura, valores de ejemplo no reales)**:
  `{userStatus: {name: "<redactado>", email: "<redactado>",
  planStatus: {planInfo: {teamsTier: "<ej: PRO>", planName: "<ej: Pro>",
  monthlyPromptCredits: 0, monthlyFlowCredits: 0},
  availablePromptCredits: 0, availableFlowCredits: 0},
  cascadeModelConfigData: {clientModelConfigs: [{label: "<ej: Gemini 3 Pro>",
  modelOrAlias: {model: "<id>"}, quotaInfo: {remainingFraction: 0.0–1.0,
  resetTime: "<RFC3339>"}}]}, userTier: {id: "<redactado>", name: "<ej: Pro>",
  description: "…"}}}`. Además el cliente valida `response.code ∈ {0,"0","OK",…}`.
  **No hay ventana de 5 h**: es por modelo, igual que la nube.
- **Modo sin IDE** del mismo proyecto (`GOOGLE_API`): `POST
  https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist
  {metadata:{ideType:"ANTIGRAVITY"}}` → `{cloudaicompanionProject,
  currentTier/paidTier}`; luego `POST /v1internal:fetchAvailableModels {project}`
  → `{models: {<id>: {quotaInfo: {remainingFraction, resetTime}}}}` — idéntico a
  lo que hace Atic hoy. Su `weeklyLimitChecker` es detección **semanal**, no 5 h.
- Otros referentes: `jazzenchen/agent-hud-open` (Rust/Tauri, 1 k ★) lista
  Antigravity con cuota entre 27 agentes, sin documentar 5 h; no se encontró un
  «CodexBar» con método local distinto (el encargo lo citaba como ejemplo, no se
  localizó repo con ese nombre y ese endpoint).

## 5. Conclusión y recomendación para Atic

- **¿Se puede obtener la ventana de 5 h en local?** Con lo observado, **no**.
  `GetUserStatus` local devuelve lo mismo que la nube (fracción + reset por
  modelo). El tipo con `window` (`RetrieveUserQuotaSummary` → `QuotaSummaryBucket`)
  existe en el binario pero sin valores confirmados; podría ser el lugar donde
  Google expondría una ventana corta si alguna vez lo hace, pero hoy no hay
  prueba de ello.
- **¿Es más fiable que la nube?** No para Atic: exige IDE abierto, parseo de
  `ps`, token CSRF efímero, TLS autofirmado y sonda de puertos; falla en
  CLI-solo (caso de esta máquina). La nube funciona con el OAuth del keychain
  que Atic ya maneja (incluido refresh), igual que el modo `GOOGLE_API` del
  watcher.
- **Recomendación concreta (Rust, sin romper lo actual)**:
  1. Mantener `fetch_account_usage()` sobre `fetchAvailableModels` como fuente
     única de las dos barras semanales.
  2. Si se quiere explorar el `window` sin prometer nada en UI, añadir un lector
     secundario solo cuando haya IDE: reutilizar el token del keychain y hacer
     `POST https://cloudcode-pa.googleapis.com/v1internal:RetrieveUserQuotaSummary`
     (o el path `JetskiService/...` equivalente) con el mismo Bearer; parsear
     `quotaSummary.groups[].buckets[] → {bucketId, displayName, remaining{oneof
     remainingFraction|remainingAmount}, resetTime, window}` y loguear el
     `window` observado. Solo si aparece un bucket con ventana ≈ 5 h, mapearlo a
     un `QuotaWindow { kind: "5h", minutes: 300, … }` nuevo; mientras tanto
     mantener la nota `pill.quota.agy.no5h`.
  3. No implementar descubrimiento de `language_server` (ps/lsof/CSRF) en la
     pill: más frágil y sin dato extra probado. El `GetUserStatus` local solo
     tendría sentido como fallback si la nube falla **y** el IDE está abierto.

## 6. Qué quedó sin confirmar

- Valores reales del campo `QuotaSummaryBucket.window` (¿enum de duración?
  ¿`5h`/`7d`?). Requiere IDE abierto + traza del `RetrieveUserQuotaSummary`
  (o del `FetchQuotaStatus` de `aicode/v1main`) con sus `window`/`quotaType`.
- Si `GetModelStatuses` aporta algo distinto a `quotaInfo` por modelo (en el
  watcher no se usa; en `agy` aparece junto a `availableModels`).
- Comportamiento en Windows/Linux del descubrimiento (documentado por código
  ajeno, no verificado aquí).
- Si una cuenta de pago/Teams ve buckets distintos (aquí solo hay cuenta
  personal con CLI).
