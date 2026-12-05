# WatchDogPro

[![Build](https://github.com/NaturalDevCR/WatchDogPro/actions/workflows/build.yml/badge.svg)](https://github.com/NaturalDevCR/WatchDogPro/actions/workflows/build.yml)

**Español** · [English](#english)

WatchDogPro es un *watchdog* de procesos para Windows. Corre como servicio de
Windows, mantiene en ejecución las aplicaciones que usted configure y las
reinicia automáticamente cuando se cierran o fallan. Incluye un panel de
control de escritorio (español / inglés) para administrarlo.

## Características

- **Servicio de Windows** (`WatchDogPro`, inicio automático, se recupera solo si falla).
- **Tres modos de ejecución** por proceso:
  - **Sesión de usuario**: la aplicación aparece en el escritorio del usuario
    que tiene la sesión iniciada en la consola; espera a que alguien inicie sesión.
  - **Sistema**: como LocalSystem, en segundo plano (sin ventanas visibles).
  - **Otra cuenta**: con usuario y contraseña, en segundo plano.
- **Reinicio con espera progresiva**: si un proceso falla repetidamente en menos
  de 30 s, la espera se duplica (hasta 5 min) para no saturar el equipo.
- **Sin duplicados**: si el proceso ya está corriendo (por ejemplo, tras
  reiniciar o actualizar el servicio), WatchDogPro lo adopta en vez de abrir otro.
- **Cierre del árbol completo**: al detener o reiniciar un proceso se cierran
  también los procesos hijos (Job Objects).
- **Contraseñas cifradas** con DPAPI del equipo; nunca se guardan en texto plano.
- **Panel de control**: estado en vivo (PID, tiempo activo, reinicios, último
  código de salida, errores), iniciar / detener / reiniciar procesos y el
  servicio, editor de procesos, visor del registro y ajustes.
- **Bandeja del sistema**: al cerrar la ventana el panel sigue junto al reloj;
  opción para abrirlo automáticamente al iniciar sesión (activada por defecto).
  El servicio supervisa los procesos aunque el panel esté cerrado.
- **Escritorio Remoto**: en modo «Sesión de usuario» la aplicación se abre en la
  sesión de consola o, si no hay nadie ahí, en la sesión RDP activa (o desconectada).
- **Ejecutar como administrador** (modo sesión): usa el token completo del
  usuario conectado, sin aviso de UAC; útil para programas antiguos.
- **Instalador** NSIS que registra e inicia el servicio y lo elimina al desinstalar.

## Instalación

1. Descargue `WatchDogPro_<versión>_x64-setup.exe` desde
   [Releases](https://github.com/NaturalDevCR/WatchDogPro/releases/latest).
2. Ejecútelo (requiere permisos de administrador). Al terminar, el servicio
   **WatchDogPro** queda instalado e iniciado.
3. Abra **WatchDogPro** desde el menú Inicio y agregue los procesos a supervisar.

> El instalador no está firmado digitalmente, por lo que Windows SmartScreen
> puede mostrar una advertencia. Use «Más información → Ejecutar de todas formas»
> y verifique el archivo con `SHA256SUMS.txt` de la Release.

Requisitos: Windows 10 / 11 o Windows Server 2016+ (x64). El panel usa
WebView2, que ya viene incluido en Windows 10/11; el instalador lo descarga si falta.

### Instalación sin interfaz

`watchdog_service.exe` (incluido en la Release y en la carpeta de instalación)
se puede usar solo, desde una consola de administrador:

```bat
watchdog_service.exe install     :: registra (o actualiza) e inicia el servicio
watchdog_service.exe status      :: estado actual en JSON
watchdog_service.exe stop | start
watchdog_service.exe uninstall   :: detiene y elimina el servicio
watchdog_service.exe run         :: ejecuta el watchdog en la consola (depuración)
```

## Configuración

Todo se guarda en `%ProgramData%\WatchDogPro\`:

| Archivo | Contenido |
| --- | --- |
| `config.json` | Procesos supervisados (el panel lo edita por usted). |
| `logs\watchdog_rCURRENT.log` | Registro del servicio (rotación a 5 MB, se guardan 5). |

Al instalar o iniciar el servicio, esa carpeta queda restringida a
Administradores y SYSTEM (los usuarios solo pueden leer), porque cualquier
programa listado en `config.json` puede ejecutarse como SYSTEM.

Ejemplo de `config.json`:

```json
{
  "version": 1,
  "check_interval_secs": 2,
  "processes": [
    {
      "id": "pos",
      "name": "Servidor POS",
      "path": "C:\\POS\\pos-server.exe",
      "args": "--port 8080",
      "run_as": "system",
      "enabled": true,
      "restart_delay_secs": 5
    }
  ]
}
```

El servicio detecta los cambios del archivo automáticamente. Si el archivo
tiene un error, mantiene la última configuración válida y el panel muestra el problema.

## Cómo funciona

```
┌──────────────────────┐  config.json   ┌──────────────────────────────┐
│ Panel (Tauri, admin) │ ─────────────▶ │ Servicio WatchDogPro (SYSTEM) │
│                      │ ◀── \\.\pipe ──│  supervisa / reinicia         │
└──────────────────────┘   WatchDogPro  └──────────────┬───────────────┘
                                                       │ CreateProcess(AsUser)
                                                       ▼
                                             Aplicaciones supervisadas
```

- `watchdog_common`: formato de configuración, protocolo IPC y cifrado DPAPI.
- `watchdog_service`: servicio de Windows. La lógica de supervisión
  (`supervisor.rs`) es independiente de la plataforma y tiene pruebas unitarias;
  `winproc.rs` contiene las llamadas Win32.
- `watchdog_panel`: panel de escritorio Tauri 2 (HTML/CSS/JS sin dependencias).
  Se ejecuta elevado porque modifica la configuración y controla el servicio.

## Desarrollo

Requisitos: Rust estable (MSVC), Node.js 20+ y, para el instalador, Windows.

```powershell
cargo test --workspace
cargo build --release -p watchdog_service
New-Item -ItemType Directory -Force watchdog_panel/src-tauri/binaries
Copy-Item target/release/watchdog_service.exe watchdog_panel/src-tauri/binaries/watchdog_service-x86_64-pc-windows-msvc.exe
cd watchdog_panel
npm ci
npx tauri build      # genera target/release/bundle/nsis/WatchDogPro_<versión>_x64-setup.exe
```

La interfaz también se puede abrir en un navegador normal (`watchdog_panel/src/index.html`
servido por cualquier servidor estático) con datos de demostración.

### CI y publicación

GitHub Actions (`.github/workflows/build.yml`) en cada push:

1. `cargo fmt`, `clippy -D warnings` y pruebas unitarias en Windows.
2. Prueba real del servicio: lo instala, supervisa `ping.exe`, lo mata y
   comprueba que se reinicia, reinicia el servicio (sin duplicados), lo
   deshabilita, revisa los permisos de la carpeta y lo desinstala.
3. Construye el instalador, lo instala y desinstala en silencio para verificarlo.
4. Con una etiqueta `vX.Y.Z` publica la Release con el instalador,
   `watchdog_service.exe` y `SHA256SUMS.txt`.

Para publicar una versión: actualice `version` en `Cargo.toml` (raíz) y
`watchdog_panel/package.json`, y luego:

```bash
git tag v1.0.1 && git push origin v1.0.1
```

---

## English

WatchDogPro is a process watchdog for Windows. It runs as a Windows service,
keeps the applications you configure running and restarts them automatically
when they exit or crash. A desktop control panel (Spanish / English) manages it.

- Three launch modes per process: **user session** (visible on the logged-on
  user's desktop), **system** (LocalSystem, background) and **another account**
  (username/password, background).
- Exponential restart backoff for crash loops (up to 5 min), adoption of already
  running instances (no duplicates after a service restart), whole process-tree
  termination via Job Objects, DPAPI-encrypted passwords.
- User-session mode works over Remote Desktop (console session first, then the
  active or disconnected RDP session) and can run apps as administrator.
- The panel lives in the notification area and can open at logon; the service
  supervises processes even when the panel is closed.
- Live status in the panel (PID, uptime, restarts, last exit code, errors),
  start/stop/restart of processes and of the service, log viewer.
- NSIS installer that registers and starts the service; the uninstaller removes it.

**Install:** download `WatchDogPro_<version>_x64-setup.exe` from
[Releases](https://github.com/NaturalDevCR/WatchDogPro/releases/latest) and
run it as administrator, then open **WatchDogPro** from the Start menu.
The installer is not code-signed, so SmartScreen may warn; verify it with
`SHA256SUMS.txt`.

Configuration and logs live in `%ProgramData%\WatchDogPro\` (restricted to
Administrators/SYSTEM). `watchdog_service.exe install | uninstall | start | stop |
status | run` manages the service from an elevated console.

## Licencia / License

[MIT](LICENSE) © 2026 NaturalDevCR
