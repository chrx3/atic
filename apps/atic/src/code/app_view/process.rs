//! El árbol de procesos de una copia: se lanza aparte, se le junta la salida y se mata entero.
//!
//! Solo se señala lo que nació de aquí. En Unix cada copia va en su propio grupo de procesos
//! (más los descendientes que se hayan cambiado de grupo), con un guardián que la mata si Atic
//! muere de golpe; en Windows, en un Job Object que el sistema cierra solo en ese caso.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

/// Cuántas líneas de salida se guardan y cuánto mide a lo más cada una.
const LOG_LINES: usize = 2000;
const LINE_CHARS: usize = 1000;

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// La salida (stdout y stderr) de la compilación y de la app, las últimas líneas.
#[derive(Default)]
pub struct Log {
    lines: Mutex<(VecDeque<String>, u64)>,
}

impl Log {
    /// Para las pruebas: mientras se tenga, nadie puede anotar ni, por lo tanto, lanzar.
    #[cfg(test)]
    pub fn hold(&self) -> impl Drop + '_ {
        locked(&self.lines)
    }

    pub fn push(&self, line: &str) {
        let mut lines = locked(&self.lines);
        lines.0.push_back(line.chars().take(LINE_CHARS).collect());
        lines.1 += 1;
        while lines.0.len() > LOG_LINES {
            lines.0.pop_front();
        }
    }

    /// Las últimas `count` líneas, sin pasar de `max_chars` en total.
    pub fn tail(&self, count: usize, max_chars: usize) -> String {
        let lines = locked(&self.lines);
        let mut picked = Vec::new();
        let mut size = 0;
        for line in lines.0.iter().rev().take(count) {
            size += line.len() + 1;
            if size > max_chars && !picked.is_empty() {
                break;
            }
            picked.push(line.as_str());
        }
        picked.reverse();
        picked.join("\n")
    }

    /// Cuántas líneas han llegado en total, para mirar después solo las nuevas.
    pub fn mark(&self) -> u64 {
        locked(&self.lines).1
    }

    /// ¿Alguna línea desde `mark` contiene `text`?
    pub fn contains_since(&self, mark: u64, text: &str) -> bool {
        let lines = locked(&self.lines);
        let new = usize::try_from(lines.1.saturating_sub(mark)).unwrap_or(usize::MAX);
        lines.0.iter().rev().take(new).any(|line| line.contains(text))
    }
}

/// Lee un flujo línea a línea hasta que se cierre, aunque no sea UTF-8.
fn pump(stream: impl Read + Send + 'static, log: Arc<Log>) {
    let _ = std::thread::Builder::new().name("atic-app-log".into()).spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            // Con tope: una app que escribe sin saltos de línea no llena la memoria.
            match reader.by_ref().take(64 * 1024).read_until(b'\n', &mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(_) => log.push(String::from_utf8_lossy(&bytes).trim_end_matches(['\r', '\n'])),
            }
        }
    });
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::os::unix::process::CommandExt;

    /// El guardián: mientras Atic viva no hace nada; si muere sin cerrar la copia (un golpe, un
    /// reinicio), mata el grupo. Se va solo cuando el grupo ya no existe.
    const GUARD: &str = r#"while kill -0 "$1" 2>/dev/null; do kill -0 -- "-$2" 2>/dev/null || exit 0; sleep 2; done
kill -TERM -- "-$2" 2>/dev/null; sleep 3; kill -KILL -- "-$2" 2>/dev/null"#;

    pub struct Group {
        leader: i32,
        guard: Mutex<Option<Child>>,
    }

    pub fn prepare(command: &mut Command) {
        command.process_group(0);
    }

    impl Group {
        pub fn new(child: &Child) -> Self {
            let leader = child.id() as i32;
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", GUARD, "atic-app-guard", &std::process::id().to_string(), &leader.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            Self { leader, guard: Mutex::new(command.spawn().ok()) }
        }

        /// ¿Queda alguien en el grupo? Mientras quede, su id no se reutiliza.
        pub fn alive(&self) -> bool {
            // SAFETY: con señal 0 solo se consulta.
            unsafe { libc::kill(-self.leader, 0) == 0 }
        }

        /// El proceso lanzado, los de su grupo y sus descendientes.
        pub fn pids(&self, root_running: bool) -> Vec<u32> {
            let output = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid="]).output();
            let table = output.map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default();
            descendants(&table, self.leader as u32, root_running)
        }

        /// Pide que se cierren y, pasado un momento, los mata.
        pub fn kill(&self, root_running: bool, grace: std::time::Duration) {
            // La foto de la familia se toma antes de matar al padre: después quedan huérfanos.
            let family = self.pids(root_running);
            let signal = |signal: i32| {
                // SAFETY: señales a procesos que nacieron de aquí.
                unsafe {
                    if self.alive() {
                        libc::kill(-self.leader, signal);
                    }
                    for pid in &family {
                        libc::kill(*pid as i32, signal);
                    }
                }
            };
            if family.is_empty() && !self.alive() {
                self.drop_guard();
                return;
            }
            signal(libc::SIGTERM);
            let deadline = std::time::Instant::now() + grace;
            // SAFETY: con señal 0 solo se consulta.
            while std::time::Instant::now() < deadline && (self.alive() || family.iter().any(|pid| unsafe { libc::kill(*pid as i32, 0) == 0 })) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            signal(libc::SIGKILL);
            self.drop_guard();
        }

        fn drop_guard(&self) {
            if let Some(mut guard) = locked(&self.guard).take() {
                let _ = guard.kill();
                let _ = guard.wait();
            }
        }
    }

    /// De la tabla de `ps` (pid, padre, grupo): los del grupo `root` y los que descienden de
    /// `root`. Si la raíz ya terminó, solo los del grupo (su pid podría ser de otro).
    pub fn descendants(table: &str, root: u32, root_running: bool) -> Vec<u32> {
        let rows: Vec<(u32, u32, u32)> = table
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace().map(|part| part.parse::<u32>().ok());
                Some((parts.next()??, parts.next()??, parts.next()??))
            })
            .collect();
        let mut family: Vec<u32> = rows.iter().filter(|(pid, _, group)| *group == root || (root_running && *pid == root)).map(|row| row.0).collect();
        let mut next = 0;
        while next < family.len() {
            let parent = family[next];
            for (pid, ppid, _) in &rows {
                if *ppid == parent && !family.contains(pid) {
                    family.push(*pid);
                }
            }
            next += 1;
        }
        family.retain(|pid| *pid > 1 && *pid != std::process::id());
        family
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// Cuántos procesos se leen del Job.
    const MAX_PIDS: usize = 256;

    pub struct Group {
        job: Option<isize>,
        leader: u32,
    }

    pub fn prepare(command: &mut Command) {
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    impl Group {
        pub fn new(child: &Child) -> Self {
            // SAFETY: handles propios; el Job se cierra en `drop`.
            let job = unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    None
                } else {
                    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    let set = SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        &info as *const _ as *const _,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    );
                    if set == 0 || AssignProcessToJobObject(job, child.as_raw_handle() as _) == 0 {
                        CloseHandle(job);
                        None
                    } else {
                        Some(job as isize)
                    }
                }
            };
            Self { job, leader: child.id() }
        }

        pub fn alive(&self) -> bool {
            !self.pids(false).is_empty()
        }

        pub fn pids(&self, root_running: bool) -> Vec<u32> {
            let Some(job) = self.job else {
                return if root_running { vec![self.leader] } else { Vec::new() };
            };
            #[repr(C)]
            struct List {
                header: JOBOBJECT_BASIC_PROCESS_ID_LIST,
                more: [usize; MAX_PIDS],
            }
            // SAFETY: `list` tiene espacio para la cabecera y `MAX_PIDS` más.
            unsafe {
                let mut list: List = std::mem::zeroed();
                let ok = QueryInformationJobObject(job as _, JobObjectBasicProcessIdList, &mut list as *mut _ as *mut _, std::mem::size_of::<List>() as u32, std::ptr::null_mut());
                if ok == 0 {
                    return Vec::new();
                }
                let count = (list.header.NumberOfProcessIdsInList as usize).min(MAX_PIDS);
                let first = list.header.ProcessIdList.as_ptr();
                (0..count).map(|n| *first.add(n) as u32).collect()
            }
        }

        pub fn kill(&self, _root_running: bool, _grace: std::time::Duration) {
            if let Some(job) = self.job {
                // SAFETY: el Job es nuestro.
                unsafe { TerminateJobObject(job as _, 1) };
            }
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            if let Some(job) = self.job {
                // SAFETY: se cierra una sola vez.
                unsafe { CloseHandle(job as _) };
            }
        }
    }
}

/// Un proceso lanzado y todo lo que nazca de él.
pub struct Tree {
    child: Mutex<Child>,
    group: os::Group,
}

impl Tree {
    /// Lanza `command` sin entrada, con su salida a `log` y en su propio árbol.
    pub fn spawn(command: &mut Command, log: &Arc<Log>) -> io::Result<Tree> {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        os::prepare(command);
        let mut child = command.spawn()?;
        let group = os::Group::new(&child);
        if let Some(out) = child.stdout.take() {
            pump(out, log.clone());
        }
        if let Some(err) = child.stderr.take() {
            pump(err, log.clone());
        }
        Ok(Tree { child: Mutex::new(child), group })
    }

    /// Con qué terminó el proceso lanzado, si ya terminó (puede haber dejado hijos).
    pub fn exit(&self) -> Option<ExitStatus> {
        locked(&self.child).try_wait().ok().flatten()
    }

    /// Los pids vivos de este árbol.
    pub fn pids(&self) -> Vec<u32> {
        self.group.pids(self.exit().is_none())
    }

    /// Cierra el árbol entero. Llamarlo dos veces no hace nada la segunda.
    pub fn kill(&self) {
        let running = self.exit().is_none();
        if running || self.group.alive() {
            self.group.kill(running, std::time::Duration::from_millis(1500));
        }
        let mut child = locked(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn alive(pid: u32) -> bool {
        // Un zombi responde a la señal 0: se mira su estado.
        let state = Command::new("/bin/ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
        let state = String::from_utf8_lossy(&state.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    }

    fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    #[test]
    fn la_familia_son_el_grupo_y_los_descendientes() {
        let table = "  10 1 10\n 11 10 10\n 12 11 12\n 13 1 10\n 20 1 20\n 21 20 20\n";
        assert_eq!(os::descendants(table, 10, true), [10, 11, 13, 12]);
        // Terminada la raíz, su pid ya no dice nada: solo el grupo (y lo que cuelgue de él).
        assert_eq!(os::descendants("10 1 99\n 13 1 10\n", 10, false), [13]);
    }

    #[test]
    fn junta_la_salida_y_mata_el_arbol_entero() {
        let log = Arc::new(Log::default());
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & echo nieto=$!; echo error >&2; wait"]);
        let tree = Tree::spawn(&mut command, &log).unwrap();
        assert!(wait_for(|| log.contains_since(0, "nieto=") && log.contains_since(0, "error")));
        let tail = log.tail(10, 1000);
        let grandchild: u32 = tail.lines().find_map(|line| line.strip_prefix("nieto=")).unwrap().parse().unwrap();
        assert!(tree.pids().contains(&grandchild));
        assert!(alive(grandchild));
        tree.kill();
        assert!(wait_for(|| !alive(grandchild)), "el nieto sigue vivo");
        assert!(tree.exit().is_some());
        assert!(tree.pids().is_empty());
    }

    #[test]
    fn el_hijo_que_queda_solo_tambien_cae() {
        let log = Arc::new(Log::default());
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & echo nieto=$!"]);
        let tree = Tree::spawn(&mut command, &log).unwrap();
        assert!(wait_for(|| log.contains_since(0, "nieto=") && tree.exit().is_some()));
        let grandchild: u32 = log.tail(1, 100).trim_start_matches("nieto=").parse().unwrap();
        tree.kill();
        assert!(wait_for(|| !alive(grandchild)));
    }

    #[test]
    fn la_cola_del_log_respeta_el_tope() {
        let log = Log::default();
        let mark = log.mark();
        for n in 0..LOG_LINES + 10 {
            log.push(&format!("linea {n}"));
        }
        assert_eq!(log.tail(2, 1000), format!("linea {}\nlinea {}", LOG_LINES + 8, LOG_LINES + 9));
        assert_eq!(log.tail(100, 1), format!("linea {}", LOG_LINES + 9));
        assert!(log.contains_since(mark, "linea 2009"));
        assert!(!log.contains_since(log.mark(), "linea 2009"));
    }
}
