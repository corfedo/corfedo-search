use super::*;

#[test]
fn test_terraform_module() {
    let content = r#"
module "vpc" {
  source = "terraform-aws-modules/vpc/aws"
  version = "5.0.0"
}

module "ecs" {
  source = "./modules/ecs"
}
"#;
    let parser = TerraformParser;
    let edges = parser.parse_manifest("main.tf", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "terraform-aws-modules/vpc/aws");
    assert_eq!(edges[0].to.ecosystem, Ecosystem::Terraform);
}

#[test]
fn test_local_modules_skipped() {
    let content = r#"
module "local1" {
  source = "./modules/networking"
}

module "local2" {
  source = "../shared/postgres"
}

module "remote" {
  source = "hashicorp/consul/aws"
}
"#;
    let parser = TerraformParser;
    let edges = parser.parse_manifest("main.tf", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "hashicorp/consul/aws");
}

#[test]
fn test_git_module_normalization() {
    let content = r#"
module "kms" {
  source = "git::https://github.com/cloudposse/terraform-aws-kms-key.git?ref=0.7.0"
}
"#;
    let parser = TerraformParser;
    let edges = parser.parse_manifest("main.tf", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].to.name,
        "github.com/cloudposse/terraform-aws-kms-key"
    );
    assert_eq!(edges[0].to.version, "0.7.0");
}

#[test]
fn test_git_ssh_normalization() {
    let content = r#"
module "monitoring" {
  source = "git::ssh://git@github.com/acme-infra/monitoring.git//terraform/modules/aws/alerts?ref=v1.0.0"
}
"#;
    let parser = TerraformParser;
    let edges = parser.parse_manifest("main.tf", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].to.name,
        "github.com/acme-infra/monitoring"
    );
    assert_eq!(edges[0].to.version, "v1.0.0");
}

#[test]
fn test_no_container_images_extracted() {
    let content = r#"
resource "aws_ecs_task_definition" "app" {
  container_definitions = jsonencode([{
    image = "123456789.dkr.ecr.us-east-1.amazonaws.com/my-app:latest"
  }])
}
"#;
    let parser = TerraformParser;
    let edges = parser.parse_manifest("ecs.tf", content).unwrap();
    assert!(edges.is_empty());
}

fn extract(content: &str) -> Result<FileEvidence, crate::Failure> {
    crate::DepRegistry::new()
        .extract_file("main.tf", content, &crate::Isolated)
        .unwrap()
        .result
}

type Row = (String, String, Option<ReferenceKind>, Option<String>);

fn rows(content: &str) -> Vec<Row> {
    extract(content)
        .unwrap()
        .requirements
        .into_iter()
        .map(|r| (r.name, r.constraint, r.reference_kind, r.version))
        .collect()
}

fn row(name: &str, constraint: &str, kind: ReferenceKind, version: Option<&str>) -> Row {
    (
        name.into(),
        constraint.into(),
        Some(kind),
        version.map(Into::into),
    )
}

#[test]
fn registry_module_versions_are_classified() {
    let content = r#"
module "exact" {
  source  = "terraform-aws-modules/vpc/aws"
  version = "5.1.0"
}
module "prefixed" {
  source  = "app.terraform.io/acme/network/aws"
  version = "v2.0.1"
}
module "range" {
  source  = "terraform-aws-modules/eks/aws"
  version = "~> 20.0"
}
module "partial" {
  source  = "terraform-aws-modules/iam/aws"
  version = "5.1"
}
module "any" {
  source = "terraform-aws-modules/s3-bucket/aws"
}
"#;
    use ReferenceKind::{Range, Version};
    assert_eq!(
        rows(content),
        [
            row(
                "terraform-aws-modules/vpc/aws",
                "5.1.0",
                Version,
                Some("5.1.0")
            ),
            row(
                "app.terraform.io/acme/network/aws",
                "v2.0.1",
                Version,
                Some("2.0.1")
            ),
            row("terraform-aws-modules/eks/aws", "~> 20.0", Range, None),
            row("terraform-aws-modules/iam/aws", "5.1", Range, None),
            row("terraform-aws-modules/s3-bucket/aws", "", Range, None),
        ]
    );
}

#[test]
fn a_module_version_that_is_not_a_literal_is_a_gap() {
    let content = r#"
module "vpc" {
  source  = "terraform-aws-modules/vpc/aws"
  version = var.vpc_version
}
module "latest" {
  source  = "terraform-aws-modules/vpc/aws"
  version = "latest"
}
"#;
    let e = extract(content).unwrap();
    let gaps: Vec<_> = e
        .requirements
        .iter()
        .map(|r| {
            (
                r.constraint.as_str(),
                r.reference_kind,
                r.gap.as_ref().map(|g| g.kind),
            )
        })
        .collect();
    assert_eq!(
        gaps,
        [
            ("var.vpc_version", None, Some(GapKind::UnsupportedForm)),
            ("latest", None, Some(GapKind::UnsupportedForm)),
        ]
    );
}

#[test]
fn values_before_source_are_skipped_at_their_own_depth() {
    let content = r#"
module "label" {
  for_each = local.enabled ? var.buckets : {}
  tags = merge(var.tags, {
    Name = "x"
  })
  ids = [
    for k, v in var.map : v.id
    if v.enabled
  ]
  name = (
    var.long
    ? "a"
    : "b"
  )
  source  = "cloudposse/label/null"
  version = "0.25.0"
}
"#;
    assert_eq!(
        rows(content),
        [row(
            "cloudposse/label/null",
            "0.25.0",
            ReferenceKind::Version,
            Some("0.25.0")
        )]
    );
}

#[test]
fn heredocs_templates_and_comments_are_skipped() {
    let content = concat!(
        "# hash comment\n",
        "// slash comment\n",
        "/* block\n   comment with module \"x\" { source = \"a/b/c\" } */\n",
        "locals {\n",
        "  policy = <<EOF\n{ \"unbalanced\": [\nmodule \"fake\" {\nEOF\n",
        "  indented = <<-EOT\n    ${jsonencode({\n      a = \"}\"\n    })}\n    EOT   \n",
        "  nested = \"${ \"}\" } and ${var.a}\"\n",
        "  literal = \"$${not.a.template} %%{also}\"\n",
        "  directive = \"%{ if var.x }yes%{ endif }\"\n",
        "}\n",
        "variable \"one\" { default = 1 }\n",
        "module \"m\" { source = \"hashicorp/consul/aws\" }\n",
    );
    assert_eq!(
        rows(content),
        [row("hashicorp/consul/aws", "", ReferenceKind::Range, None)]
    );
}

#[test]
fn git_url_and_local_modules_keep_their_rules() {
    let content = r#"
module "git" {
  source  = "git::https://example.com/org/network.git?ref=v1.2.0"
  version = "1.0.0"
}
module "url" {
  source = "https://example.com/modules/vpc.zip"
}
module "local" {
  source = "./modules/x"
}
module "computed" {
  source = "${var.base}/x"
}
"#;
    let e = extract(content).unwrap();
    let rows: Vec<_> = e
        .requirements
        .iter()
        .map(|r| (r.name.as_str(), r.constraint.as_str(), r.reference_kind))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "example.com/org/network",
                "v1.2.0",
                Some(ReferenceKind::Symbolic)
            ),
            (
                "example.com/modules/vpc.zip",
                "",
                Some(ReferenceKind::Location)
            ),
        ]
    );
}

#[test]
fn a_file_the_tokenizer_rejects_is_malformed() {
    for content in [
        "module \"x\" {\n  source = \"a/b/c\"\n",
        "locals {\n  a = [1, 2\n}\n",
        "locals {\n  a = \"open\n}\n",
        "locals {\n  a = <<EOF\nno end\n}\n",
        "locals {\n  a = \"${var.x\"\n}\n",
        "/* open comment\n",
        "locals {\n  a = (1]\n}\n",
        "}\n",
        "locals {\n  = 1\n}\n",
        "locals {\n  a =\n}\n",
    ] {
        let failure = extract(content).unwrap_err();
        assert_eq!(
            (failure.outcome, failure.code),
            (crate::FileOutcome::Malformed, Some("syntax")),
            "{content}"
        );
    }
}

#[test]
fn required_providers_are_classified_by_the_table() {
    let content = r#"
terraform {
  required_version = ">= 1.5"
  backend "s3" {
    bucket = "x"
  }
  required_providers {
    exact = {
      source  = "hashicorp/exact"
      version = "5.40.0"
    }
    equals = {
      source  = "hashicorp/equals"
      version = "= 5.40.0"
    }
    prerelease = { source = "hashicorp/prerelease", version = "5.0.0-beta1" }
    partial = {
      source  = "hashicorp/partial"
      version = "5.40"
    }
    pessimistic = {
      source  = "hashicorp/pessimistic"
      version = "~> 5.0"
    }
    clauses = {
      source  = "hashicorp/clauses"
      version = ">= 4.0, != 4.5.0, < 6"
    }
    absent = {
      source = "hashicorp/absent"
    }
    blank = {
      source  = "hashicorp/blank"
      version = ""
    }
  }
}
provider "aws" {
  version = "1.0.0"
}
"#;
    use ReferenceKind::{Range, Version};
    let name = |t: &str| format!("registry.terraform.io/hashicorp/{t}");
    assert_eq!(
        rows(content),
        [
            row(&name("exact"), "5.40.0", Version, Some("5.40.0")),
            row(&name("equals"), "= 5.40.0", Version, Some("5.40.0")),
            row(
                &name("prerelease"),
                "5.0.0-beta1",
                Version,
                Some("5.0.0-beta1")
            ),
            row(&name("partial"), "5.40", Range, None),
            row(&name("pessimistic"), "~> 5.0", Range, None),
            row(&name("clauses"), ">= 4.0, != 4.5.0, < 6", Range, None),
            row(&name("absent"), "", Range, None),
            row(&name("blank"), "", Range, None),
        ]
    );
    let e = extract(content).unwrap();
    assert!(
        e.requirements
            .iter()
            .all(|r| r.dep_kind == Some(DepKind::Runtime)
                && r.source_kind == Some(SourceKind::Registry)
                && r.source.as_deref() == Some("registry.terraform.io")
                && r.from.is_none()
                && r.strength == Some(crate::payload::Strength::Strict))
    );
}

#[test]
fn other_provider_versions_are_gaps() {
    let content = r#"
terraform {
  required_providers {
    latest = {
      source  = "hashicorp/latest"
      version = "latest"
    }
    prefixed = {
      source  = "hashicorp/prefixed"
      version = "~> v2.0"
    }
    computed = {
      source  = "hashicorp/computed"
      version = var.provider_version
    }
    templated = {
      source  = "hashicorp/templated"
      version = "~> ${var.major}.0"
    }
  }
}
"#;
    let e = extract(content).unwrap();
    let gaps: Vec<_> = e
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.constraint.as_str(),
                r.reference_kind,
                r.gap.as_ref().map(|g| g.kind),
            )
        })
        .collect();
    let gap = Some(GapKind::UnsupportedForm);
    assert_eq!(
        gaps,
        [
            (
                "registry.terraform.io/hashicorp/latest",
                "latest",
                None,
                gap
            ),
            (
                "registry.terraform.io/hashicorp/prefixed",
                "~> v2.0",
                None,
                gap
            ),
            (
                "registry.terraform.io/hashicorp/computed",
                "var.provider_version",
                None,
                gap
            ),
            (
                "registry.terraform.io/hashicorp/templated",
                "~> ${var.major}.0",
                None,
                gap
            ),
        ]
    );
}

#[test]
fn provider_addresses_take_the_lock_file_form() {
    let content = r#"
terraform {
  required_providers {
    azapi = {
      source = "Azure/azapi"
    }
    quoted = { "source" : "Hashicorp/Quoted" }
    mirror = {
      source  = "Terraform.Example.com/Acme/Mirror"
      version = "~> 1.0"
      configuration_aliases = [mirror.east, mirror.west]
    }
    random = "~> 3.1"
    Local = {}
    terraform = {}
    builtin = { source = "terraform.io/builtin/terraform" }
    computed = { source = var.source }
    deep = { source = "a/b/c/d" }
    empty = { source = "" }
  }
}
"#;
    use ReferenceKind::Range;
    assert_eq!(
        rows(content),
        [
            row("registry.terraform.io/azure/azapi", "", Range, None),
            row("registry.terraform.io/hashicorp/quoted", "", Range, None),
            row("terraform.example.com/acme/mirror", "~> 1.0", Range, None),
            row(
                "registry.terraform.io/hashicorp/random",
                "~> 3.1",
                Range,
                None
            ),
            row("registry.terraform.io/hashicorp/local", "", Range, None),
        ]
    );
    let e = extract(content).unwrap();
    assert_eq!(
        e.requirements[2].source.as_deref(),
        Some("terraform.example.com")
    );
}

#[test]
fn only_the_top_level_terraform_block_declares_providers() {
    let content = r#"
module "m" {
  source = "hashicorp/consul/aws"
  required_providers {
    aws = "~> 1.0"
  }
}
resource "x" "y" {
  terraform {
    required_providers {
      aws = "~> 2.0"
    }
  }
}
terraform {
  required_providers {
    aws = "~> 3.0"
  }
}
"#;
    use ReferenceKind::Range;
    assert_eq!(
        rows(content),
        [
            row("hashicorp/consul/aws", "", Range, None),
            row("registry.terraform.io/hashicorp/aws", "~> 3.0", Range, None),
        ]
    );
}

const OPENTOFU_LOCK: &str = r#"
provider "registry.opentofu.org/hashicorp/aws" {
  version = "5.40.0"
}
provider "registry.opentofu.org/hashicorp/random" {
  version = "3.6.0"
}
provider "registry.terraform.io/hashicorp/random" {
  version = "3.6.0"
}
"#;

#[test]
fn a_provider_without_a_host_takes_the_opentofu_host_its_lock_records_only() {
    let versions = r#"
terraform {
  required_providers {
    aws    = { source = "hashicorp/aws" }
    random = { source = "hashicorp/random" }
    tls    = { source = "hashicorp/tls" }
    google = { source = "registry.terraform.io/hashicorp/google" }
  }
}
"#;
    let files = [
        ("infra/.terraform.lock.hcl", OPENTOFU_LOCK),
        ("infra/versions.tf", versions),
        ("other/versions.tf", versions),
    ];
    let names = |path: &str| -> Vec<String> {
        crate::DepRegistry::new()
            .extract_file(path, versions, &crate::checkout::Files(&files))
            .unwrap()
            .result
            .unwrap()
            .requirements
            .into_iter()
            .map(|r| format!("{} {}", r.name, r.source.unwrap()))
            .collect()
    };
    assert_eq!(
        names("infra/versions.tf"),
        [
            "registry.opentofu.org/hashicorp/aws registry.opentofu.org",
            "registry.terraform.io/hashicorp/random registry.terraform.io",
            "registry.terraform.io/hashicorp/tls registry.terraform.io",
            "registry.terraform.io/hashicorp/google registry.terraform.io",
        ]
    );
    assert!(names("other/versions.tf")[0].starts_with("registry.terraform.io/hashicorp/aws"));
}

const LOCK: &str = r#"
provider "registry.terraform.io/hashicorp/aws" {
  version     = "5.40.0"
  constraints = "~> 5.0"
}
provider "registry.terraform.io/hashicorp/tls" {
  version     = "4.0.5"
  constraints = ">= 4.0.0"
}
provider "registry.terraform.io/hashicorp/null" {
  version = "3.2.2"
}
"#;

/// The lock's packages as (name, is_direct) and its requirements as (name, constraint, resolved_to, resolution).
#[allow(clippy::type_complexity)]
fn lock_roots(
    files: &[(&str, &str)],
    lock: &str,
) -> (
    Vec<(String, Option<bool>)>,
    Vec<(String, String, Option<u32>, Option<Resolution>)>,
) {
    let path = files
        .iter()
        .map(|(p, _)| *p)
        .find(|p| p.ends_with(".terraform.lock.hcl"))
        .unwrap();
    let e = crate::DepRegistry::new()
        .extract_file(path, lock, &crate::checkout::Files(files))
        .unwrap()
        .result
        .unwrap();
    (
        e.packages
            .into_iter()
            .map(|p| (p.name, p.is_direct))
            .collect(),
        e.requirements
            .into_iter()
            .map(|r| (r.name, r.constraint, r.resolved_to, r.resolution))
            .collect(),
    )
}

fn tf(name: &str) -> String {
    format!("registry.terraform.io/hashicorp/{name}")
}

#[test]
fn providers_the_lock_directory_declares_are_roots_resolved_to_their_entries() {
    let versions = "terraform {\n  required_providers {\n    aws = { source = \"hashicorp/aws\", version = \"~> 5.0\" }\n    null = { source = \"hashicorp/null\" }\n  }\n}\n";
    let module =
        "terraform {\n  required_providers {\n    tls = { source = \"hashicorp/tls\" }\n  }\n}\n";
    let files = [
        ("live/.terraform.lock.hcl", LOCK),
        (
            "live/main.tf",
            "module \"x\" {\n  source = \"./modules/x\"\n}\n",
        ),
        ("live/versions.tf", versions),
        ("live/modules/x/versions.tf", module),
    ];
    let lock = Some(Resolution::LockfileEntry);
    assert_eq!(
        lock_roots(&files, LOCK),
        (
            vec![
                (tf("aws"), Some(true)),
                (tf("tls"), None),
                (tf("null"), Some(true))
            ],
            vec![
                (tf("aws"), "~> 5.0".into(), Some(0), lock),
                (tf("null"), String::new(), Some(2), lock),
            ]
        )
    );
}

#[test]
fn a_lock_without_tf_files_beside_it_has_no_roots() {
    let files = [
        ("live/prod/.terraform.lock.hcl", LOCK),
        ("live/prod/versions.tf.json", "{}"),
        (
            "live/versions.tf",
            "terraform {\n  required_providers {\n    aws = \"~> 5.0\"\n  }\n}\n",
        ),
    ];
    let (packages, requirements) = lock_roots(&files, LOCK);
    assert!(packages.iter().all(|(_, direct)| direct.is_none()));
    assert!(requirements.is_empty());
}

#[test]
fn a_tf_file_that_does_not_parse_declares_no_lock_roots() {
    let files = [
        ("live/.terraform.lock.hcl", LOCK),
        (
            "live/broken.tf",
            "terraform {\n  required_providers {\n    aws = \"~> 5.0\"\n",
        ),
        (
            "live/versions.tf",
            "terraform {\n  required_providers {\n    tls = \"~> 4.0\"\n  }\n}\n",
        ),
    ];
    let (packages, requirements) = lock_roots(&files, LOCK);
    assert_eq!(
        packages,
        [
            (tf("aws"), None),
            (tf("tls"), Some(true)),
            (tf("null"), None)
        ]
    );
    assert_eq!(requirements.len(), 1);
    assert_eq!(requirements[0].2, Some(1));
}

#[test]
fn lock_roots_match_declarations_on_the_opentofu_host() {
    let files = [
        ("infra/.terraform.lock.hcl", OPENTOFU_LOCK),
        (
            "infra/versions.tf",
            "terraform {\n  required_providers {\n    aws = { source = \"hashicorp/aws\" }\n    random = \"~> 3.0\"\n  }\n}\n",
        ),
    ];
    let (packages, requirements) = lock_roots(&files, OPENTOFU_LOCK);
    assert_eq!(
        packages,
        [
            (
                "registry.opentofu.org/hashicorp/aws".to_string(),
                Some(true)
            ),
            ("registry.opentofu.org/hashicorp/random".to_string(), None),
            (tf("random"), Some(true)),
        ]
    );
    assert_eq!(
        requirements
            .iter()
            .map(|r| (r.0.as_str(), r.2))
            .collect::<Vec<_>>(),
        [
            ("registry.opentofu.org/hashicorp/aws", Some(0)),
            ("registry.terraform.io/hashicorp/random", Some(2)),
        ]
    );
}
