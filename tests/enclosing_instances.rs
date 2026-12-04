//! Diagnoser for `this`, `C.this`, `C.super` og `q.new` som javac: i konstruktørprologen, med
//! klasser som ikke omslutter koden, og når et brukerfelt kolliderer med `this$0`.
mod common;

use common::compare_diagnostics;

#[test]
fn constructor_prologues_cannot_reference_the_object() {
    compare_diagnostics(
        "prologue",
        &[(
            "Prologue.java",
            r#"import java.util.function.Supplier;

class Prologue {
    interface Named {
        default String name() {
            return "";
        }
    }

    class Inner extends AssertionError implements Named {
        Inner() {
            super(Inner.super.toString());
        }
        Inner(int i) {
            this(Inner.this.toString());
        }
        Inner(boolean b) {
            super(AssertionError.this.toString());
        }
        Inner(char c) {
            this(Named.super.name());
        }
        Inner(long l) {
            super(Named.this.name());
        }
        Inner(double d) {
            this(Inner.this::toString);
        }
        Inner(float f) {
            super(this.toString());
        }
        Inner(Object o) {
            super(new Member());
        }
        Inner(String s) {
            super(s);
        }
        Inner(Supplier<String> s) {
            super(s);
        }
    }

    class Member {}

    class Base {
        Base(Object o) {}
    }

    class Sub extends Base {
        Sub() {
            super(new Sub(1));
        }
        Sub(int i) {
            super(null);
        }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn qualifiers_must_be_enclosing_classes_or_instances() {
    compare_diagnostics(
        "qualifiers",
        &[(
            "Qualifiers.java",
            r#"class Qualifiers {
    interface T {
        int f = 0;
        default int m() {
            return 0;
        }
    }
    interface T1 extends T {}

    static class Nested {}
    class Y {}

    class X implements T1 {
        int i = T1.super.f;
        int j = T1.super.m();
        Y[] ys;
        Object a = null.new Y();
        Object b = ys.new Y();
        Object c = new Qualifiers().new Nested();
        Object d = "s".new Y();
        Object e = new Qualifiers().new Missing();
        Object f = i.new Y();
        Object g = ((Runnable) null).new Y();
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn fields_cannot_reuse_a_superclass_enclosing_instance_field() {
    for (name, order) in [("synthetic-ab", [0, 1]), ("synthetic-ba", [1, 0])] {
        let files = [
            (
                "p/Outer.java",
                r#"package p;

class Outer {
    class Super {
        Object outer = Outer.this;
    }
}
"#,
            ),
            (
                "p/Sub.java",
                r#"package p;

class Sub extends Outer.Super {
    Sub(Outer o) {
        o.super();
    }
    Outer this$0 = null;
    String this$1 = null;
}
"#,
            ),
        ];
        compare_diagnostics(name, &[files[order[0]], files[order[1]]], &[]);
    }
}

#[test]
fn anonymous_initializers_read_the_creators_unassigned_fields() {
    compare_diagnostics(
        "anonymous-fields",
        &[(
            "Fields.java",
            r#"class Fields {
    final int x;
    final int y;
    final Object early = new Object() {
        int a = x;
        int b() {
            return y;
        }
    };

    {
        x = 1;
    }

    Fields() {
        y = 2;
        Object late = new Object() {
            int c = x + y;
        };
    }
}

class Repeated {
    final int x;
    final int y;
    Object a = new Object() { int f = x; int g = x + y; };
    Object b = new Object() { int f = x; int g = y; };
    int z = x;
    Repeated() { x = 1; y = 2; }
}

class Statics {
    static {
        Object a = new Object() { Object b = C; };
    }
    static final Object C = new Object() {};
}
"#,
        )],
        &[],
    );
}
