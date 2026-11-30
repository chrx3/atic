# Uso de agentes: qué muestra cada proveedor y de dónde sale

El panel «Uso de agentes» (`apps/atic/src/usage.rs` y `apps/atic/src/usage/view.rs`)
pinta lo que arma `apps/atic/src/quota/` (`QuotaWindow`: `kind`, `minutes`,
`used_percent`, `resets_at`). Regla de la casa, sin excepciones: **un 0 % solo
se muestra cuando el proveedor lo dice**; sin dato se muestra el motivo
(«sin dato», sesión vencida…), nunca una barra inventada.

## Inventario por proveedor

| Proveedor | De dónde se lee hoy | Ventanas que traen esos datos | Qué muestra Atic |
| --- | --- | --- | --- |
| Claude | `GET api.anthropic.com/api/oauth/usage` con el OAuth de `~/.claude/.credentials.json` (o el llavero en macOS, o `CLAUDE_CODE_OAUTH_TOKEN`). Código: `quota/claude_usage.rs` | `five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet`, `seven_day_<modelo>` (incluidos los que llegan en `limits[].weekly_scoped`, como Fable) y `extra_usage` | 5 h, Semana, semanales por modelo (Opus, Sonnet, Fable y los que vengan) y Extra. Una ventana sin `utilization` **no** se muestra (antes se pintaba como 0 %: corregido) |
| Codex | Rollouts de `~/.codex/sessions/**/*.jsonl` (`primary`/`secondary` con `used_percent`, `window_minutes` y `resets_at` en segundos); si todo venció, `codex app-server` (`account/rateLimits/read`). Código: `quota/codex_usage.rs` | `primary` (300 min) y `secondary` (10080 min) | 5 h y Semana, etiquetadas por sus minutos. Dato viejo se marca «hace …» |
| OpenCode (Go) | `GET opencode.ai/zen/go/v1/usage` con la clave de `auth.json` o de la tabla `credential` (v2). Código: `quota/opencode_usage.rs` | `rolling`, `weekly`, `monthly` | 5 h, Semana y Mes, en ese orden |
| Cursor | Dashboard: `POST .../get-current-period-usage` (`autoPercentUsed`/`apiPercentUsed`); si no, `usage-summary`; último recurso, eventos agregados (eso no es cupo: solo gasto on-demand). Código: `quota/cursor_usage.rs` | Auto y API del período (o `monthly` por `includedSpend/limit`); el corte es el fin del período | Auto y API (o Mes) más el gasto on-demand si lo hay |
| Antigravity | `POST cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels`, el mismo endpoint privado del cliente oficial. Por modelo trae `quotaInfo { remainingFraction, resetTime }` y nada más. Código: `quota/antigravity_usage.rs` | Una fracción semanal por grupo de modelos: «Gemini models» y «Claude and GPT models» (el TUI las muestra igual) | Dos barras semanales («Gemini sem.» y «Claude+GPT sem.») con su reinicio. **No hay ventana de 5 h en los datos**: la tarjeta lo dice con su nota al pie en vez de insinuarla |
| Grok | `GET cli-chat-proxy.grok.com/v1/billing?format=credits` con el bearer de `~/.grok/auth.json`. Código: `quota/grok_usage.rs` | `creditUsagePercent` semanal | Una barra semanal. Sin ese campo, error (no se inventa nada) |

## Lo que se corrigió

- **Antigravity**: se confirmó en el código y en sus pruebas que su fuente no
  expone ventana de 5 horas (ni ningún otro campo temporal además del
  `resetTime` semanal por modelo). La tarjeta muestra las dos semanales con su
  reinicio real y la nota «Antigravity no informa ventana de 5 h»
  (`pill.quota.agy.no5h`, en español e inglés). Si Google publica una ventana
  corta mañana, `group_windows` la ignoraría: habría que capturarla y mapearla.
- **Claude**: una ventana presente pero sin `utilization` se pintaba como 0 %.
  Ahora se descarta (y si ninguna trae dato, la fila muestra el error en vez
  de una fila de ceros).
- **Resto**: Codex, OpenCode, Cursor y Grok ya mostraban todo lo que sus
  fuentes exponen y nada inventado; solo se sumaron pruebas que lo dejan
  escrito con sus JSON crudos.

## Pruebas

Cada lector de cuota trae sus pruebas con cuerpos reales (o con la forma real)
de su proveedor: `quota/claude_usage.rs`, `quota/codex_usage.rs`,
`quota/opencode_usage.rs`, `quota/cursor_usage.rs`,
`quota/antigravity_usage.rs`, `quota/grok_usage.rs`, más el mapeo a filas en
`quota/mod.rs` y las etiquetas en `usage.rs`. Nada visual se prueba copiando la
implementación: solo qué ventanas salen de cada dato.

## Pendiente (fuera de este encargo)

- `code/agent_details.rs` muestra el `kind` crudo (`7d:gemini`) en vez de la
  etiqueta (`window_label`); no se tocó porque es de otro dueño.
- Revisar la tarjeta en claro y oscuro con `PILL_OPEN=uso` (no se pudo
  compilar en esta sesión: compilar la pill es pesado y quedó para después).
