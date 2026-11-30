use super::*;
use crate::checkout::Files;
use crate::payload::Requirement;

#[test]
fn test_basic_pom() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>my-app</artifactId>
    <version>1.0.0</version>
    <dependencies>
        <dependency>
            <groupId>com.google.guava</groupId>
            <artifactId>guava</artifactId>
            <version>31.1-jre</version>
        </dependency>
        <dependency>
            <groupId>junit</groupId>
            <artifactId>junit</artifactId>
            <version>4.13.2</version>
            <scope>test</scope>
        </dependency>
        <dependency>
            <groupId>javax.servlet</groupId>
            <artifactId>servlet-api</artifactId>
            <version>2.5</version>
            <scope>provided</scope>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    assert_eq!(edges.len(), 3);

    let guava = edges
        .iter()
        .find(|e| e.to.name == "com.google.guava:guava")
        .unwrap();
    assert_eq!(guava.from.name, "com.example:my-app");
    assert_eq!(guava.from.version, "1.0.0");
    assert_eq!(guava.to.version, "31.1-jre");
    assert_eq!(guava.dep_kind, DepKind::Runtime);
    assert_eq!(guava.resolution_kind, ResolutionKind::Declared);

    let junit = edges.iter().find(|e| e.to.name == "junit:junit").unwrap();
    assert_eq!(junit.dep_kind, DepKind::Dev);

    let servlet = edges
        .iter()
        .find(|e| e.to.name == "javax.servlet:servlet-api")
        .unwrap();
    assert_eq!(servlet.dep_kind, DepKind::Optional);
}

#[test]
fn test_dependency_management() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>parent</artifactId>
    <dependencyManagement>
        <dependencies>
            <dependency>
                <groupId>org.springframework</groupId>
                <artifactId>spring-core</artifactId>
                <version>6.1.0</version>
            </dependency>
        </dependencies>
    </dependencyManagement>
    <dependencies>
        <dependency>
            <groupId>com.fasterxml.jackson.core</groupId>
            <artifactId>jackson-databind</artifactId>
            <version>2.16.0</version>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    // A managed version is not a dependency.
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].to.name,
        "com.fasterxml.jackson.core:jackson-databind"
    );
}

#[test]
fn test_property_placeholder_version() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>app</artifactId>
    <dependencies>
        <dependency>
            <groupId>org.slf4j</groupId>
            <artifactId>slf4j-api</artifactId>
            <version>${slf4j.version}</version>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    assert_eq!(edges.len(), 1);
    // Property placeholder preserved as-is
    assert_eq!(edges[0].to.version, "${slf4j.version}");
}

#[test]
fn test_plugin_dependencies_skipped() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>app</artifactId>
    <build>
        <plugins>
            <plugin>
                <groupId>org.apache.maven.plugins</groupId>
                <artifactId>maven-compiler-plugin</artifactId>
                <dependencies>
                    <dependency>
                        <groupId>org.codehaus.plexus</groupId>
                        <artifactId>plexus-utils</artifactId>
                        <version>3.0</version>
                    </dependency>
                </dependencies>
            </plugin>
        </plugins>
    </build>
    <dependencies>
        <dependency>
            <groupId>com.example</groupId>
            <artifactId>real-dep</artifactId>
            <version>1.0</version>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "com.example:real-dep");
}

#[test]
fn test_no_version() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>app</artifactId>
    <dependencies>
        <dependency>
            <groupId>org.slf4j</groupId>
            <artifactId>slf4j-api</artifactId>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.version, "");
}

#[test]
fn test_parse_lock_returns_none() {
    let parser = MavenParser;
    let result = parser.parse_lock("pom.xml", "<project/>").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.myorg</groupId>
    <artifactId>my-lib</artifactId>
    <version>2.0.0</version>
</project>"#;
    let parser = MavenParser;
    let pkgs = parser.published_packages("pom.xml", xml);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "com.myorg:my-lib");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Maven);
}

#[test]
fn test_invalid_xml() {
    let parser = MavenParser;
    let result = parser.parse_manifest("pom.xml", "not xml <<<<");
    assert!(result.is_err());
}

#[test]
fn test_system_scope() {
    let xml = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>app</artifactId>
    <dependencies>
        <dependency>
            <groupId>com.oracle</groupId>
            <artifactId>ojdbc8</artifactId>
            <version>21.1.0</version>
            <scope>system</scope>
        </dependency>
    </dependencies>
</project>"#;
    let parser = MavenParser;
    let edges = parser.parse_manifest("pom.xml", xml).unwrap();
    assert_eq!(edges[0].dep_kind, DepKind::Build);
}

#[test]
fn test_specs_follow_maven_version_semantics() {
    use ReferenceKind::{Range, Symbolic, Version};
    use Strength::{Preferred, Strict};
    let some = |v: &str| Some(v.to_string());
    assert_eq!(
        maven_spec("2.16.0"),
        Some((Version, Some(Preferred), some("2.16.0")))
    );
    assert_eq!(
        maven_spec("[2.16.0]"),
        Some((Version, Some(Strict), some("2.16.0")))
    );
    assert_eq!(maven_spec("[1.0,2.0)"), Some((Range, Some(Strict), None)));
    assert_eq!(maven_spec("(,1.0]"), Some((Range, Some(Strict), None)));
    assert_eq!(maven_spec("LATEST"), Some((Symbolic, None, None)));
    assert_eq!(maven_spec("RELEASE"), Some((Symbolic, None, None)));
    assert_eq!(maven_spec("${jackson.version}"), None);
    assert_eq!(maven_spec(""), None);
}

const PARENT: &str = r#"<project>
    <groupId>com.example</groupId>
    <artifactId>parent</artifactId>
    <version>2.0.0</version>
    <properties>
        <jackson.version>2.16.0</jackson.version>
    </properties>
    <dependencyManagement>
        <dependencies>
            <dependency>
                <groupId>org.slf4j</groupId>
                <artifactId>slf4j-api</artifactId>
                <version>[2.0.9]</version>
            </dependency>
            <dependency>
                <groupId>org.springframework.boot</groupId>
                <artifactId>spring-boot-dependencies</artifactId>
                <version>3.2.0</version>
                <type>pom</type>
                <scope>import</scope>
            </dependency>
        </dependencies>
    </dependencyManagement>
</project>"#;

const MODULE: &str = r#"<project>
    <parent>
        <groupId>com.example</groupId>
        <artifactId>parent</artifactId>
        <version>2.0.0</version>
    </parent>
    <artifactId>app</artifactId>
    <dependencies>
        <dependency>
            <groupId>com.fasterxml.jackson.core</groupId>
            <artifactId>jackson-databind</artifactId>
            <version>${jackson.version}</version>
        </dependency>
        <dependency>
            <groupId>org.slf4j</groupId>
            <artifactId>slf4j-api</artifactId>
        </dependency>
        <dependency>
            <groupId>${project.groupId}</groupId>
            <artifactId>core</artifactId>
            <version>${project.version}</version>
        </dependency>
        <dependency>
            <groupId>org.springframework.boot</groupId>
            <artifactId>spring-boot-starter</artifactId>
        </dependency>
        <dependency>
            <groupId>io.netty</groupId>
            <artifactId>netty-all</artifactId>
            <version>${netty.version}</version>
        </dependency>
    </dependencies>
</project>"#;

#[test]
fn test_parent_properties_and_managed_versions_fill_requirements() {
    let checkout = Files(&[("pom.xml", PARENT), ("app/pom.xml", MODULE)]);
    let evidence = MavenParser
        .parse_manifest_in("app/pom.xml", MODULE, &checkout)
        .unwrap();
    let r: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| (r.name.as_str(), r))
        .collect();
    assert_eq!(r.len(), 5);

    let supplied = |path: &str, property: Option<&str>, value: &str| {
        Some(Supplied {
            path: path.into(),
            property: property.map(Into::into),
            value: value.into(),
        })
    };
    let (_, jackson) = r[0];
    assert_eq!(jackson.constraint, "${jackson.version}");
    assert_eq!(
        (jackson.reference_kind, jackson.strength),
        (Some(ReferenceKind::Version), Some(Strength::Preferred))
    );
    assert_eq!(
        jackson.supplied,
        supplied("pom.xml", Some("jackson.version"), "2.16.0")
    );

    let (_, slf4j) = r[1];
    assert_eq!(slf4j.constraint, "");
    assert_eq!(
        (
            slf4j.reference_kind,
            slf4j.strength,
            slf4j.version.as_deref()
        ),
        (
            Some(ReferenceKind::Version),
            Some(Strength::Strict),
            Some("2.0.9")
        )
    );
    assert_eq!(slf4j.supplied, supplied("pom.xml", None, "[2.0.9]"));

    let (core, own) = r[2];
    assert_eq!(core, "com.example:core");
    assert_eq!(
        own.supplied,
        supplied("app/pom.xml", Some("project.version"), "2.0.0")
    );

    // A version an imported BOM may manage and an undefined property stay gaps.
    let gaps: Vec<_> = r[3..]
        .iter()
        .map(|(_, r)| (r.reference_kind, r.supplied.clone(), r.gap.clone()))
        .collect();
    assert_eq!(
        gaps,
        vec![
            (None, None, Some(Gap::of(GapKind::ManagedOutsideCheckout))),
            (
                None,
                None,
                Some(Gap::about(GapKind::UnresolvedProperty, "netty.version"))
            ),
        ]
    );
}

#[test]
fn test_parent_with_other_coordinates_is_not_inherited() {
    let aggregator = r#"<project>
    <groupId>com.example</groupId>
    <artifactId>aggregator</artifactId>
    <properties><jackson.version>2.16.0</jackson.version></properties>
</project>"#;
    let checkout = Files(&[("pom.xml", aggregator), ("app/pom.xml", MODULE)]);
    let evidence = MavenParser
        .parse_manifest_in("app/pom.xml", MODULE, &checkout)
        .unwrap();
    assert_eq!(evidence.requirements[0].supplied, None);
    assert_eq!(evidence.requirements[1].supplied, None);
    // The declared parent is outside the checkout, so it may manage the version.
    assert_eq!(
        evidence.requirements[1].gap,
        Some(Gap::of(GapKind::ManagedOutsideCheckout))
    );
    // The project's own coordinates still come from its parent declaration.
    assert_eq!(
        evidence.requirements[2]
            .supplied
            .as_ref()
            .map(|f| f.value.as_str()),
        Some("2.0.0")
    );
}

#[test]
fn test_parent_cycle_ends_lineage() {
    let looping = r#"<project>
    <parent><groupId>g</groupId><artifactId>a</artifactId><relativePath>pom.xml</relativePath></parent>
    <groupId>g</groupId>
    <artifactId>a</artifactId>
    <dependencies>
        <dependency><groupId>x</groupId><artifactId>y</artifactId><version>${missing}</version></dependency>
    </dependencies>
</project>"#;
    let checkout = Files(&[("pom.xml", looping)]);
    let evidence = MavenParser
        .parse_manifest_in("pom.xml", looping, &checkout)
        .unwrap();
    assert_eq!(evidence.requirements.len(), 1);
    assert_eq!(evidence.requirements[0].supplied, None);
    assert_eq!(
        evidence.requirements[0].gap,
        Some(Gap::about(GapKind::UnresolvedProperty, "missing"))
    );
}

#[test]
fn test_managed_keys_are_interpolated_in_the_projects_context() {
    let parent = r#"<project>
    <groupId>com.example</groupId>
    <artifactId>parent</artifactId>
    <version>1.0.0</version>
    <dependencyManagement>
        <dependencies>
            <dependency>
                <groupId>${project.groupId}</groupId>
                <artifactId>core</artifactId>
                <version>${project.version}</version>
            </dependency>
        </dependencies>
    </dependencyManagement>
</project>"#;
    let module = r#"<project>
    <parent><groupId>com.example</groupId><artifactId>parent</artifactId><version>1.0.0</version></parent>
    <artifactId>app</artifactId>
    <dependencies>
        <dependency><groupId>com.example</groupId><artifactId>core</artifactId></dependency>
    </dependencies>
</project>"#;
    let checkout = Files(&[("pom.xml", parent), ("app/pom.xml", module)]);
    let evidence = MavenParser
        .parse_manifest_in("app/pom.xml", module, &checkout)
        .unwrap();
    let r = &evidence.requirements[0];
    assert_eq!(
        r.supplied,
        Some(Supplied {
            value: "1.0.0".into(),
            path: "app/pom.xml".into(),
            property: Some("project.version".into()),
        })
    );
    assert_eq!(r.gap, None);
}

#[test]
fn test_profile_dependencies_are_conditional() {
    let pom = r#"<project>
    <groupId>g</groupId><artifactId>a</artifactId>
    <dependencies>
        <dependency><groupId>x</groupId><artifactId>always</artifactId><version>1.0</version></dependency>
        <dependency><groupId>x</groupId><artifactId>newest</artifactId><version>LATEST</version></dependency>
    </dependencies>
    <profiles>
        <profile>
            <dependencies>
                <dependency><groupId>x</groupId><artifactId>managed</artifactId></dependency>
            </dependencies>
            <dependencyManagement>
                <dependencies>
                    <dependency><groupId>x</groupId><artifactId>managed</artifactId><version>2.0</version></dependency>
                </dependencies>
            </dependencyManagement>
            <id>ci</id>
        </profile>
        <profile>
            <dependencies>
                <dependency><groupId>x</groupId><artifactId>unnamed</artifactId><version>3.0</version></dependency>
            </dependencies>
        </profile>
    </profiles>
</project>"#;
    let evidence = MavenParser
        .parse_manifest_in("pom.xml", pom, &crate::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r: &Requirement| {
            (
                r.name.as_str(),
                r.reference_kind,
                r.supplied.as_ref().map(|s| s.value.as_str()),
                r.condition.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("x:always", Some(ReferenceKind::Version), None, None),
            ("x:newest", Some(ReferenceKind::Symbolic), None, None),
            (
                "x:managed",
                Some(ReferenceKind::Version),
                Some("2.0"),
                Some("ci")
            ),
            (
                "x:unnamed",
                Some(ReferenceKind::Version),
                None,
                Some("default")
            ),
        ]
    );
}

/// A checkout that counts reads and keeps parsed forms.
struct Counting<'a> {
    files: Files<'a>,
    reads: std::cell::RefCell<HashMap<String, usize>>,
    parsed: crate::ParsedFiles,
}

impl Checkout for Counting<'_> {
    fn files_named(&self, dir: &str, name: &str) -> Vec<String> {
        self.files.files_named(dir, name)
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        self.files.files_in(dir)
    }

    fn read(&self, path: &str) -> Option<String> {
        *self.reads.borrow_mut().entry(path.into()).or_default() += 1;
        self.files.read(path)
    }

    fn parsed(&self) -> Option<&crate::ParsedFiles> {
        Some(&self.parsed)
    }
}

#[test]
fn test_parent_is_parsed_once_per_extraction() {
    let checkout = Counting {
        files: Files(&[
            ("pom.xml", PARENT),
            ("a/pom.xml", MODULE),
            ("b/pom.xml", MODULE),
        ]),
        reads: Default::default(),
        parsed: Default::default(),
    };
    for path in ["a/pom.xml", "b/pom.xml"] {
        let evidence = MavenParser
            .parse_manifest_in(path, MODULE, &checkout)
            .unwrap();
        assert_eq!(
            evidence.requirements[0]
                .supplied
                .as_ref()
                .map(|s| s.value.as_str()),
            Some("2.16.0")
        );
    }
    assert_eq!(
        *checkout.reads.borrow(),
        HashMap::from([("pom.xml".to_string(), 1)])
    );
}

#[test]
fn test_profile_properties_and_placeholders_are_gaps() {
    let pom = r#"<project>
    <groupId>g</groupId><artifactId>a</artifactId><version>1.0</version>
    <properties><lib.version>2.0</lib.version><plain.version>3.0</plain.version></properties>
    <dependencies>
        <dependency><groupId>x</groupId><artifactId>lib</artifactId><version>${lib.version}</version></dependency>
        <dependency><groupId>x</groupId><artifactId>plain</artifactId><version>${plain.version}</version></dependency>
        <dependency><groupId>x</groupId><artifactId>template</artifactId><version>@project.version@</version></dependency>
    </dependencies>
    <profiles>
        <profile>
            <id>next</id>
            <properties><lib.version>2.1</lib.version></properties>
        </profile>
    </profiles>
</project>"#;
    let evidence = MavenParser
        .parse_manifest_in("pom.xml", pom, &crate::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r: &Requirement| {
            (
                r.name.as_str(),
                r.reference_kind,
                r.supplied.as_ref().map(|s| s.value.as_str()),
                r.gap.clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "x:lib",
                None,
                None,
                Some(Gap::about(GapKind::UnresolvedProperty, "lib.version"))
            ),
            ("x:plain", Some(ReferenceKind::Version), Some("3.0"), None),
            (
                "x:template",
                None,
                None,
                Some(Gap::about(GapKind::UnsupportedForm, "@project.version@"))
            ),
        ]
    );
}
