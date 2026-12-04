mod common;

use common::{Workspace, compare_diagnostics, compare_program, jdk, ravac, success};

const ANONYMOUS: &str = r#"package demo;
import java.lang.annotation.*;
import java.lang.reflect.AnnotatedType;
import java.util.Arrays;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface B {}
class Box<T> {}
interface Shape {}
public class Main {
    static Object boxed() { return new @A Box<@B String>() {}; }
    static Object shaped() { return new @A Shape() {}; }
    class Inner {}
    Object inner() { return new @A Inner(); }
    Object anonymousInner() { return new @A Inner() {}; }
    static void print(AnnotatedType type) {
        System.out.println(Arrays.toString(type.getAnnotations()));
        if (type instanceof java.lang.reflect.AnnotatedParameterizedType p) {
            System.out.println(Arrays.toString(p.getAnnotatedActualTypeArguments()[0].getAnnotations()));
        }
    }
    public static void main(String[] args) {
        print(boxed().getClass().getAnnotatedSuperclass());
        print(shaped().getClass().getAnnotatedInterfaces()[0]);
    }
}"#;

#[test]
fn annotated_anonymous_supertypes_match_javac() {
    let output = compare_program("anonymous-type-annotations", ANONYMOUS);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "[@demo.A()]\n[@demo.B()]\n[@demo.A()]\n"
    );
}

const NESTED: &str = r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface B {}
interface Shape {}
enum Kind { X { Object m() { return new @A Shape() {}; } }; Object m() { return null; } }
public class Main {
    class Inner<T> {
        static Object fromStatic() { return new @A Shape() {}; }
        Object nested() { return new Object() { Object x() { return new @A Shape() {}; } }; }
    }
    class Plain {}
    static class Nested<T> {}
    class I1 { class I2 { static Object s() { return new @A Shape() {}; } } }
    static Object fromStatic() { return new @A Shape() {}; }
    Object fromInstance() { return new @A Shape() {}; }
    Object fromLambda() { Runnable r = () -> { Object o = new @A Shape() {}; }; return r; }
    static Object fromLocal() { class L { Object x() { return new @A Shape() {}; } } return new L(); }
    Object arguments() { return new Inner<@B String>() {}; }
    Object leading() { return new @A Inner<@B String>(); }
    Object array() { return new @A Plain[3]; }
    Object staticArguments() { return new Nested<@B String>() {}; }
    Object qualified() { return new @A Main.Plain(); }
    Object member() { return new Main.@A Plain(); }
}"#;

/// `NEW`- og `CLASS_EXTENDS`-annotasjoner i alle klassefiler, uten bytekodeposisjon.
fn instruction_annotations(dir: &std::path::Path) -> Vec<String> {
    let mut classes: Vec<_> = std::fs::read_dir(dir.join("demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    classes.sort();
    let mut lines = vec![];
    for class in classes {
        let name = format!("demo.{}", class.trim_end_matches(".class"));
        let listing = success(jdk("javap").args(["-v", "-p", "-cp"]).arg(dir).arg(&name));
        for line in String::from_utf8(listing.stdout).unwrap().lines() {
            if let Some((_, rest)) = line.split_once("(): ")
                && (rest.starts_with("NEW") || rest.starts_with("CLASS_EXTENDS"))
            {
                let rest = rest.split_once(", location").map_or("", |(_, l)| l);
                let kind = if line.contains("NEW") {
                    "NEW"
                } else {
                    "CLASS_EXTENDS"
                };
                lines.push(format!("{name} {kind}{rest}"));
            }
        }
    }
    lines
}

#[test]
fn type_annotations_on_allocations_match_javac() {
    let workspace = Workspace::new("allocation-type-annotations");
    let dir = &workspace.0;
    let source = dir.join("Main.java");
    std::fs::write(&source, NESTED).unwrap();
    let mut listings = vec![];
    for (name, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
        let out = dir.join(name);
        success(compiler.arg("-d").arg(&out).arg(&source));
        listings.push(instruction_annotations(&out));
    }
    assert!(listings[0].len() > 15, "{:?}", listings[0]);
    assert_eq!(listings[0], listings[1]);
}

#[test]
fn annotated_class_literals_are_rejected_like_javac() {
    compare_diagnostics(
        "annotated-class-literals",
        &[(
            "Literals.java",
            r#"import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface A {}
            @interface B { int value(); }
            class Literals {
                Object a = @A int.class;
                Object b = String @A [] @B(0) [].class;
                Object c = @A java.util.List.class;
                Object d = int[].class;
            }"#,
        )],
        &[],
    );
}
