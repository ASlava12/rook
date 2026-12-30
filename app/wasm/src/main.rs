//! One invocation per process. No WASI, filesystem, clocks, environment or host imports.
use std::io::{self, Read, Write};
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder};

const MAX_CODE: usize = 512 * 1024;
const MAX_TEXT: usize = 32768;

fn execute(code: &[u8], input: &[u8]) -> Result<Vec<u8>, &'static str> {
    if code.len() > MAX_CODE || input.len() > MAX_TEXT || std::str::from_utf8(input).is_err() {
        return Err("input");
    }
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, code).map_err(|_| "invalid")?;
    if module.imports().next().is_some() {
        return Err("imports");
    }
    let limits = StoreLimitsBuilder::new()
        .memory_size(4 * 1024 * 1024)
        .memories(1)
        .tables(1)
        .table_elements(1024)
        .instances(1)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|state| state);
    store.set_fuel(5_000_000).map_err(|_| "fuel")?;
    let instance = Linker::new(&engine).instantiate_and_start(&mut store, &module).map_err(|_| "start")?;
    let memory = instance.get_memory(&store, "memory").ok_or("abi")?;
    let run = instance.get_typed_func::<i32, i32>(&store, "rook_text_v1").map_err(|_| "abi")?;
    memory.write(&mut store, 0, input).map_err(|_| "abi")?;
    let len = run.call(&mut store, input.len() as i32).map_err(|_| "trap")? as usize;
    if len > MAX_TEXT {
        return Err("output");
    }
    let mut buf = vec![0; len];
    memory.read(&store, 0, &mut buf).map_err(|_| "output")?;
    std::str::from_utf8(&buf).map_err(|_| "output")?;
    Ok(buf)
}

fn main() {
    rook_wasm::isolated(worker);
}

fn worker() {
    let mut frame = Vec::new();
    let result = (|| {
        io::stdin().take((MAX_CODE + MAX_TEXT + 5) as u64).read_to_end(&mut frame).ok()?;
        let (head, body) = frame.split_at_checked(4)?;
        let (code, text) = body.split_at_checked(u32::from_le_bytes(head.try_into().ok()?) as usize)?;
        match execute(code, text) {
            Ok(output) => io::stdout().write_all(&output).ok(),
            Err(reason) => {
                eprintln!("{reason}");
                None
            }
        }
    })();
    if result.is_none() {
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(body: &str) -> Result<Vec<u8>, &'static str> {
        let code=wat::parse_str(format!(r#"(module (memory (export "memory") 1) (func (export "rook_text_v1") (param i32) (result i32) {body}))"#)).unwrap();
        execute(&code, b"hello")
    }
    #[test]
    fn bounds() {
        assert_eq!(check("local.get 0").unwrap(), b"hello");
        assert_eq!(check("i32.const -1"), Err("output"));
        assert_eq!(check("i32.const 0 i32.const 255 i32.store8 i32.const 1"), Err("output"));
        assert_eq!(check("i32.const 64 memory.grow"), Err("trap"));
        assert_eq!(check("(loop br 0) unreachable"), Err("trap"));
    }
    #[test]
    fn permissions() {
        for name in ["file", "command", "network", "secret"] {
            let code = wat::parse_str(format!(r#"(module (import "rook" "{name}" (func)))"#)).unwrap();
            assert_eq!(execute(&code, b""), Err("imports"));
        }
        assert_eq!(execute(&wat::parse_str("(module (memory 65))").unwrap(), b""), Err("start"));
        assert_eq!(execute(&[0; 9], b""), Err("invalid"));
    }
    #[test]
    fn shipped_module_matches_source() {
        let code = include_bytes!("../../assets/outline.wasm");
        assert_eq!(wat::parse_str(include_str!("../outline.wat")).unwrap(), code);
        assert_eq!(
            execute(code, "# Раздел\nbody\n## Подраздел".as_bytes()).unwrap(),
            "# Раздел\n## Подраздел".as_bytes()
        );
        assert_eq!(execute(code, &vec![b'#'; MAX_TEXT]).unwrap(), b"");
    }
    #[test]
    fn embedded_line_controls() {
        let code = include_bytes!("../../assets/lines.wasm");
        assert_eq!(wat::parse_str(include_str!("../lines.wat")).unwrap(), code);
        for (text, first, last) in [
            ("", "", ""),
            ("one", "one", "one"),
            ("\n\nx\n", "\n", "x\n"),
            ("x\nдва", "x\n", "два"),
            ("a\r\nb\r\n", "a\r\n", "b\r\n"),
        ] {
            for (side, expected) in [("first", first), ("last", last)] {
                let input = format!("{{\"lines\":1,\"side\":\"{side}\"}}\n{text}");
                assert_eq!(execute(code, input.as_bytes()).unwrap(), expected.as_bytes());
            }
        }
        let mut input = b"{\"lines\":999,\"side\":\"last\"}\n".to_vec();
        let size = MAX_TEXT - input.len();
        input.resize(MAX_TEXT, b'a');
        assert_eq!(execute(code, &input).unwrap(), vec![b'a'; size]);
    }
    #[test]
    fn commits_to_markdown() {
        let code = include_bytes!("../../assets/commits.wasm");
        assert_eq!(wat::parse_str(include_str!("../commits.wat")).unwrap(), code);
        let text = format!("ignore\n{} Заголовок\n{} title", "a".repeat(40), "b".repeat(64));
        assert_eq!(
            execute(code, text.as_bytes()).unwrap(),
            "- `aaaaaaaa` Заголовок\n- `bbbbbbbb` title\n".as_bytes()
        );
        assert_eq!(execute(code, &vec![b'a'; MAX_TEXT]).unwrap(), b"");
    }
}
