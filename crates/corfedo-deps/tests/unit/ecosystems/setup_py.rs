use super::*;
use PackageSource::{SetupConditional, SetupLiteral};

fn names(content: &str) -> (Vec<(String, PackageSource)>, bool) {
    let r = read(content);
    (r.names, r.unresolved)
}

fn expected(
    names: &[(&str, PackageSource)],
    unresolved: bool,
) -> (Vec<(String, PackageSource)>, bool) {
    (
        names.iter().map(|&(n, s)| (n.to_string(), s)).collect(),
        unresolved,
    )
}

#[test]
fn literal_argument() {
    let content = "from setuptools import setup, find_packages\nsetup(\n    name=\"transformers\",\n    version='5.0',\n)\n";
    assert_eq!(
        names(content),
        expected(&[("transformers", SetupLiteral)], false)
    );
}

#[test]
fn module_variable_bound_once() {
    let content = "from setuptools import setup\nproject_name = 'jax'\n_v = load(project_name)\nsetup(name=project_name, version=_v)\n";
    assert_eq!(names(content), expected(&[("jax", SetupLiteral)], false));
}

#[test]
fn literal_per_branch_and_computed_branch() {
    // The shape of mlx's setup.py: a `partial(setup, …)` alias, one call with a literal and one whose name is
    // bound in each branch of an `if`/`elif`/`else`.
    let content = r#"
from functools import partial
from setuptools import setup

def toolkit_version():
    name = "not-this"
    return 12

if __name__ == "__main__":
    _setup = partial(setup, version="1.0")
    if not build_backend:
        _setup(name="mlx", packages=packages)
    else:
        if build_macos:
            name = "mlx-metal"
        elif build_cuda:
            toolkit = toolkit_version()
            name = f"mlx-cuda-{toolkit}"
        else:
            name = "mlx-cpu"
        _setup(name=name, packages=["mlx"])
"#;
    assert_eq!(
        names(content),
        expected(
            &[
                ("mlx", SetupLiteral),
                ("mlx-metal", SetupConditional),
                ("mlx-cpu", SetupConditional)
            ],
            true
        )
    );
}

#[test]
fn environment_default() {
    let content = "import os\nfrom setuptools import setup\nsetup(\n    name=os.environ.get(\"TRITON_WHEEL_NAME\", \"triton\"),\n)\n";
    assert_eq!(
        names(content),
        expected(&[("triton", SetupConditional)], false)
    );
    let content = "import os\nimport setuptools\nsetuptools.setup(name=os.getenv('PKG'))\n";
    assert_eq!(names(content), expected(&[], true));
}

#[test]
fn conditional_expression() {
    let content = "from setuptools import setup\nsetup(name=('a-gpu' if gpu else 'a'))\n";
    assert_eq!(
        names(content),
        expected(
            &[("a-gpu", SetupConditional), ("a", SetupConditional)],
            false
        )
    );
}

#[test]
fn computed_names_are_unresolved() {
    for content in [
        "from setuptools import setup\nsetup(name=f\"pkg-{suffix}\")\n",
        "from setuptools import setup\nsetup(name='pkg-' + suffix)\n",
        "from setuptools import setup\nsetup(name=get_name())\n",
        "from setuptools import setup\nfrom meta import NAME\nsetup(name=NAME)\n",
        "from setuptools import setup\nNAME = 'a'\nNAME += '-b'\nsetup(name=NAME)\n",
        "from setuptools import setup\nsetup(**metadata)\n",
        "from setuptools import setup\nsetup(name='not a name')\n",
    ] {
        assert_eq!(names(content), expected(&[], true), "{content}");
    }
}

#[test]
fn other_calls_are_not_setup_calls() {
    let content = "from setuptools import setup, Extension\nExtension(name='ext')\nBackend(name='b')\nsetup(name='pkg')\n";
    assert_eq!(names(content), expected(&[("pkg", SetupLiteral)], false));
    let content = "from setuptools import setup as _setup\ndef setup(name): pass\nsetup(name='x')\n_setup(name='pkg')\n";
    assert_eq!(names(content), expected(&[("pkg", SetupLiteral)], false));
}

#[test]
fn a_call_without_a_name_reads_it_elsewhere() {
    let content = "from setuptools import setup
if __name__ == '__main__':
    setup(ext_modules=extensions)
";
    assert_eq!(names(content), expected(&[], false));
}
