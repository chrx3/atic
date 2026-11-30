# Primer uso de Atic Code: instalar → iniciar sesión → listo

Cómo conecta una persona no técnica su primer proveedor de IA en Atic Code,
paso a paso, sin saber nada de terminales. La tarjeta «Conecta un proveedor
para chatear» la guía: un solo botón principal por estado, siempre con la
acción siguiente.

## El recorrido (igual para los seis)

| Paso | Lo que ve la persona | Lo que hace | Qué detecta Atic | Qué pasa si falla |
| --- | --- | --- | --- | --- |
| 1. Elegir | Cuadrícula de 6 proveedores con su estado | Toca la celda del proveedor | Nada (solo selección; elegir uno listo lo confirma como agente del chat) | — |
| 2. Instalar | «Instalar \<nombre\>» y la lista de lo que falta | Toca «Instalar \<nombre\>» | El comando corre en la terminal, a la vista | La tarjeta dice en una frase qué pasó, con «Reintentar» y «Ver la terminal» |
| 3. Instalando | «Instalando… Esto puede tardar un par de minutos» + «Ver la terminal» | Espera (o mira la terminal) | El fin del comando (código 0): la tarjeta cambia sola al momento | Ver paso 2 |
| 4. Instalado | «\<nombre\> quedó instalado» en verde | Nada: el botón ya dice «Iniciar sesión» | El CLI aparece en la máquina | — |
| 5. Entrar | Ayuda paso a paso del proveedor + «Iniciar sesión» | Toca «Iniciar sesión» y sigue lo que pida la terminal | El inicio de sesión en curso: el sondeo va rápido (cada 2 s, 5 min) | Si el comando falla, la tarjeta lo dice y ofrece reintentar; si entra fuera (navegador), se detecta igual |
| 6. Entrando | La ayuda contextual + «Ver la terminal» | Entra en el navegador o la terminal y vuelve aquí | La sesión confirmada: la tarjeta se actualiza sola | A los 5 min sin sesión, vuelve al ritmo normal («Iniciar sesión» sigue ahí) |
| 7. Listo | «Listo: ya puedes chatear con \<nombre\>» en verde + «Empezar a chatear» | Toca «Empezar a chatear» | El proveedor queda como agente del chat nuevo; la tarjeta se cierra y el foco va al compositor | — |

Notas:

- La pestaña donde corrió la instalación se retitula a «Terminal» al terminar
  bien: un prompt vacío no dice que ya terminó ni qué sigue.
- Si algún proveedor ya está listo, la tarjeta no se muestra (el chat usa ese).
- Si hay cuota agotada, la tarjeta avisa y deja elegir otro (sin flujo).
- Los textos viven en `pill.es.json`/`pill.en.json` (`pill.code.setup.*`);
  la ayuda por proveedor en `agent_setup::login_help`; el flujo en
  `setup::ProviderFlow`/`next_flow`/`flow_for`.

## Qué pide cada proveedor al entrar

| Proveedor | Al tocar «Iniciar sesión» | Lo que hace la persona |
| --- | --- | --- |
| Claude | Se abre la terminal con `claude auth login` | Entra con su cuenta en el navegador que se abra y vuelve aquí |
| Codex | Se abre la terminal con `codex login` | Entra con su cuenta en el navegador que se abra y vuelve aquí |
| OpenCode | Se abre la terminal con `opencode auth login` | Sigue lo que pida ahí (navegador o clave) y vuelve aquí |
| Antigravity | Se abre la terminal con `agy` (no tiene comando de sesión) | Elige su cuenta de Google en el navegador y vuelve aquí |
| Cursor | Se abre la terminal con `cursor-agent login` | Sigue lo que pida ahí y vuelve aquí |
| Grok | Se abre la terminal con `grok login` | Sigue lo que pida ahí y vuelve aquí |

## Lista de comprobación manual (instalación nueva)

Con una instalación nueva (`bash scripts/pill-fresh-mac.sh --build`):

1. Al abrir Atic Code sin proveedores, sale la tarjeta con los 6 y
   «Volver a revisar».
2. Elegir un proveedor sin instalar: el botón dice «Instalar \<nombre\>»
   y se ve la lista de lo que falta (Node, CLI, sesión).
3. Tocar «Instalar»: la tarjeta pasa a «Instalando… Esto puede tardar
   un par de minutos» con «Ver la terminal»; la terminal corre a la vista.
4. Al terminar bien: la pestaña pasa a llamarse «Terminal» (no queda un
   prompt vacío mudo) y la tarjeta dice «\<nombre\> quedó instalado» en
   verde con «Iniciar sesión».
5. Forzar un error (p. ej. sin red): la tarjeta dice qué pasó en una frase,
   con «Reintentar» y «Ver la terminal».
6. Tocar «Iniciar sesión»: se ve la ayuda paso a paso del proveedor
   (probar Antigravity: pide Google en el navegador).
7. Entrar en el navegador: la tarjeta se actualiza sola a «Listo» sin tocar
   nada (probar también entrar con la tarjeta sin tocar, desde fuera).
8. Tocar «Empezar a chatear»: la tarjeta se cierra, el foco queda en la caja
   para escribir y el chat usa ese proveedor.
9. Con un proveedor listo, la tarjeta ya no sale al abrir Atic Code.
10. Revisar en tema claro y oscuro: el verde de éxito y los pasos se leen
    en los dos.
