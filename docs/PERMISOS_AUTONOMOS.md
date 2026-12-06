# Permisos autónomos: que los agentes dejen de pedir permiso a cada rato

Problema: al usar Atic con su orquestador, los agentes piden preguntas y permisos
todo el tiempo. Esta nota cuenta lo que ya hace Atic al respecto y lo que queda
pendiente.

## Lo que ya hay

### 1. Prompt prehecho «Trabajar sin pedir permisos»

El usuario lo copia y lo pega en SU agente (Claude, Codex, OpenCode, Cursor,
Antigravity, Grok…), que configura su propio cliente y deja de pedirle permisos.

- Fuente: `autonomy_prompt_es()` / `autonomy_prompt_en()` en
  `crates/agents/src/prompts.rs` (`autonomy_prompt(lang)` elige por idioma).
- Solo cita ajustes reales y conocidos de cada cliente
  (`AUTONOMY_ALLOWED_KEYS`; hay un test que lo comprueba):
  - Claude Code: `settings.json` → `permissions` → `allow`, `defaultMode`
    (`acceptEdits`; `bypassPermissions` solo si el usuario lo pide explícito).
  - Codex: `config.toml` → `approval_policy`, `sandbox_mode`
    (`read-only`, `workspace-write`, `full-access`).
  - OpenCode: `opencode.json` / `opencode.jsonc` → `permission` → `allow`.
  - Cursor, Antigravity, Grok: su propio ajuste de autonomía (en Antigravity
    valen `auto` y `accept-edits`); si el agente no está seguro, el prompt le
    pide que consulte su propia documentación en vez de inventar.
- El prompt explica los riesgos (proyectos de confianza, todo en git) y cómo
  deshacerlo (`ask` / `default` / `read-only` en el mismo ajuste).
- Copia desde la app: `crate::agent_prompts::autonomy_text()` (idioma de la
  pill) + `CodeView::copy_autonomy_prompt` (`code/permissions.rs`).

Dónde se muestra:

- Onboarding: paso «Autonomía» (`Step::Autonomia` en `onboarding.rs`, función
  propia `autonomy()`), con botón «Copiar prompt», la línea de riesgo y nota de
  que se puede omitir. Se puede omitir siempre.
- Menú de la barra de permisos (píldora del modo, `code/menus.rs`: `mode_menu`
  y `mode_menu_m3`): entrada «Copiar prompt: trabajar sin pedir permisos» con
  su explicación.

### 2. Modo de permisos predeterminado, en tres niveles

`AutonomyLevel` en `code/config.rs` resume el modo guardado en tres niveles
comprensibles:

- Preguntar siempre (`default`), Aceptar ediciones (`acceptEdits`),
  Autónomo, sin preguntar (`bypassPermissions`).
- El modo `plan` y los desconocidos cuentan como preguntar (lo seguro).
- El predeterminado de fábrica NO cambió: sigue siendo preguntar; nadie llega
  a Autónomo sin elegirlo a propósito.

La UI muestra una advertencia corta al elegir Autónomo: en Ajustes
(`project_defaults_m3` y `project_defaults_flat`) y el menú de permisos ya
pedía confirmación para «Omitir permisos» en Expressive.

### 2b. «Conversaciones nuevas sin pedir permisos» (opt-in)

`Configs::bypass_by_default` (`code-claude.json`, apagado de fábrica), en Ajustes →
valores del proyecto, junto a Permisos. Con él, al abrir una conversación nueva:

- Claude: `bypassPermissions` (`Configs::apply_bypass_default`).
- Codex: `full-access`; Antigravity (`agy`): `auto` (`config::acp_bypass_mode`).
- OpenCode, Cursor, Grok: no tienen un modo así; Atic contesta «sí» a cada permiso
  (`permissions::mark_allow_all`, el mismo mecanismo de «Permitir todo»).

No afecta a subagentes (los rige el techo del padre) ni a sesiones retomadas; el
modo se puede cambiar a mano en cada conversación. `agy` `auto` cuenta como
`bypassPermissions` al delegar y migrar.

### 3. Seguridad que no se toca

- El techo de permisos de un hijo no puede superar al de su padre
  (`capped_mode`, `child_ceiling`, `external_ceiling` en `code/delegate.rs`):
  no se cambió ni se cambia.
- Nada baja permisos sin que una persona lo pida y lo confirme; nada escribe
  archivos ajenos sin confirmación explícita ni copia de seguridad.

## Pendiente (4): «Hacer que Atic lo configure»

La idea: un botón «Hacer que Atic lo configure» donde Atic aplica por sí mismo
lo que sí puede configurar de forma segura y reversible en los clientes que ya
sabe configurar (patrón de `crates/agents/src/hooks.rs` y
`crates/agents/src/mcp_install.rs`), siempre con confirmación explícita que
muestre QUÉ archivo y QUÉ cambio, y con «Deshacer» que restaura la copia
(`FileBackup` en `code/permissions.rs`: `take` guarda lo que había, `restore`
lo devuelve; `None` borra lo creado).

No está implementado: escribir `settings.json`, `config.toml`,
`opencode.json`/`opencode.jsonc` ajenos desde Atic exige, por cliente, conocer
el formato exacto, no pisar comentarios ni claves ajenas (el `mcp.json` de
Cursor lleva credenciales de otros servidores), y pedir confirmación con el
diff antes de escribir. Hasta que eso exista por cliente y probado, el camino
soportado es el prompt prehecho de arriba (puntos 1–3).
