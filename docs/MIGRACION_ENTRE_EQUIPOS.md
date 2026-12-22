# Pasar las reuniones a otro equipo

Quien cambia de computador (Mac o Windows, en cualquier sentido) se lleva sus reuniones: audio,
transcripción, resumen, título y fecha. Usa el vínculo de «Mis equipos» (`crates/kvm`) y suma lo
que llega a lo que el otro ya tenga.

Primera etapa: solo reuniones, entre dos equipos vinculados. Después: exportar e importar un
archivo, los demás datos (snippets, notas, capturas, ajustes) y los chats de Atic Code.

## Reglas

- **Con permiso.** El otro equipo acepta cada traspaso en su pantalla. Sin eso no se escribe nada.
- **Se suma, nunca se pisa.** Si la reunión ya está, solo se agrega lo que le falta.
- **El original no se borra ni se modifica.**
- **De a una reunión.** Cada una es un envío `xfer2` que se retoma si se corta. Repetir el traspaso
  solo pasa las que faltan, y el tope de 20 GB por envío vale por reunión.
- **Nada a medias.** Lo recibido se junta en `migration-inbox/`, fuera de `recordings/`, y la fila de
  la base se escribe al final.
- **Sin claves ni cuentas.** Lo que llega de la red no es confiable: se valida antes de escribir.

## Flujo

1. Quien manda elige «Con audio» o «Solo textos», arma `inventory` y manda `Offer`.
2. Quien recibe calcula `wanted` y muestra una tarjeta. Si la persona acepta, abre la puerta
   (`migrate_accept`) y contesta `Answer` con lo que falta.
3. Quien manda pasa cada reunión con `migrate_files`, de a una.
4. Quien recibe la suma con `import` y contesta `ItemDone`.
5. Al final va `Finished`: se cierra la puerta y se limpia la carpeta de paso.

## Dónde está

| Parte | Archivo |
| --- | --- |
| Qué se manda y cómo entra, sin red ni interfaz | `crates/core/src/migrate.rs` |
| Los mensajes y los envíos (`CAP_MIGRATE`) | `crates/kvm/src/{proto,files,service}.rs` |
| El traspaso en la app | `apps/atic/src/migrate.rs` y `migrate_ui.rs` |

Si quien recibe tiene la limpieza automática de reuniones, borraría las antiguas recién llegadas:
la tarjeta lo dice y, al aceptar, la limpieza se apaga.
