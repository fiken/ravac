mod common;

use common::compare_diagnostics;

const LIBRARY: &str = r#"package p;

public class Lib {
    public Hidden hidden = new Hidden();
    public Hidden[] many = {};
    class Inner {}
    static class Nested {
        public static class Deep {}
    }
    protected static class Prot {
        private static class Priv {
            public static class Leaf {}
        }
    }
}

class Hidden {
    public int field;
    public void call() {}
}
"#;

#[test]
fn qualified_type_names_check_each_member() {
    compare_diagnostics(
        "qualified_types",
        &[
            ("p/Lib.java", LIBRARY),
            (
                "Use.java",
                r#"import p.Lib;

class Use extends Lib {
    Lib.Inner inner;
    Lib.Nested.Deep deep;
    Lib.Prot prot;
    Lib.Prot.Priv.Leaf leaf;
    p.Lib.Nested[] array;

    void m() throws Outer.Secret.Failure {
        Object o = (Lib.Nested) null;
        Object n = new Prot.Priv.Leaf();
    }
}

class Outer {
    private static class Secret {
        static class Failure extends Exception {}
    }
    Secret.Failure ok;
}

class Other {
    void m(Outer.Secret s) {}
    class C extends Outer.Secret {}
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn members_of_inaccessible_types_are_reported() {
    compare_diagnostics(
        "inaccessible_sites",
        &[
            ("p/Lib.java", LIBRARY),
            (
                "Use.java",
                r#"class Use {
    void m(p.Lib lib) {
        lib.hidden.field = 1;
        int n = lib.many.length;
        lib.hidden.call();
    }
}

class Super {
    Inner i;
    private class Inner {
        int f;
        void open() {}
        private void closed() {}
    }
}

class Sub extends Super {
    void m() {
        i.open();
        i.closed();
        int x = i.f;
    }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn inner_superclasses_need_an_enclosing_instance() {
    compare_diagnostics(
        "enclosing_instance",
        &[(
            "Outer.java",
            r#"class Outer {
    class Inner {}
    class Sub extends Inner {}
}

class Implicit extends Outer.Inner {}

class Explicit extends Outer.Inner {
    Explicit() {
        super();
    }
}

class Qualified extends Outer.Inner {
    Qualified(Outer o) {
        o.super();
    }
}

class Bodies extends Outer.Inner {
    Bodies() {}
    Bodies(int i) {
        int j = i;
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn inherited_member_types_report_access() {
    compare_diagnostics(
        "inherited_types",
        &[(
            "Base.java",
            r#"class Base {
    private class Hidden {}
    class Visible {}
}

class Derived extends Base {
    class A extends Hidden {}
    class B extends Visible {}
}
"#,
        )],
        &[],
    );
}

const GENERIC: &str = r#"package p;

public class G<T> {
    protected class Pr {
        public Pr() {}
    }
    class Pk {}
    protected @interface Ann {
        int x();
    }
    public static class PubBase {
        public void pm() {}
    }
    static class Pkg extends PubBase {
        public void own(int x) {}
    }
    public static Pkg get() {
        return null;
    }
}
"#;

#[test]
fn members_after_type_arguments_check_access() {
    compare_diagnostics(
        "generic_members",
        &[
            ("p/G.java", GENERIC),
            (
                "q/U.java",
                r#"package q;

import p.G;

public class U {
    G<String>.Pk pk;
    class V extends G<String>.Pr {
        V(G<String> g) {
            g.super();
        }
    }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn inaccessible_annotation_types_are_not_validated() {
    compare_diagnostics(
        "inaccessible_uses",
        &[
            ("p/G.java", GENERIC),
            (
                "q/W.java",
                r#"package q;

import p.G;

class W {
    @G.Ann(y = 1) void a() {}
    @G.Ann(x = "s") int b;
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn calls_through_inaccessible_types_check_arguments_first() {
    compare_diagnostics(
        "inaccessible_calls",
        &[
            ("p/G.java", GENERIC),
            (
                "q/Calls.java",
                r#"package q;

import p.G;

class Calls {
    void m() {
        G.get().pm(1);
        G.get().own("s");
        G.get().own(1);
    }
}
"#,
            ),
        ],
        &[],
    );
}
