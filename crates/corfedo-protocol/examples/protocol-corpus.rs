//! Wire conformance fixture driver.
#[path = "../tests/support/corpus.rs"]
mod corpus;
fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(
        args.len(),
        3,
        "usage: protocol-corpus write|check DIRECTORY"
    );
    let dir = std::path::Path::new(&args[2]);
    let cases = corpus::cases();
    if args[1] == "write" {
        std::fs::create_dir_all(dir).unwrap();
        for (name, case) in &cases {
            std::fs::write(dir.join(format!("{name}.bin")), case.encode()).unwrap();
        }
    } else {
        assert_eq!(args[1], "check");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), cases.len());
        for (name, case) in &cases {
            let bytes = std::fs::read(dir.join(format!("{name}.bin"))).unwrap();
            assert_eq!(case.decode_like(&bytes), *case, "{name}");
        }
    }
    println!("{} wire cases: {}", cases.len(), args[1]);
}
