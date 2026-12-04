mod common;

use common::compare_diagnostics;

#[test]
fn invalid_catch_alternatives_leave_the_remaining_types_available() {
    compare_diagnostics(
        "invalid-catch-alternatives",
        &[(
            "C.java",
            r#"class C {
            void test() {
                try { } catch (String text) { text.length(); text.unknown(); }
                        catch (Integer number) { number.intValue(); number.unknown(); }
                try { } catch (Integer | RuntimeException e) { e.getMessage(); e.unknown(); }
                try { } catch (String | Integer e) { e.toString(); Object field = e.value; }
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn missing_union_members_are_attributed_with_the_method_body() {
    let sources = &[
        (
            "C.java",
            r#"class C {
            void f() {
                int a = "bad";
                try {} catch (Missing | RuntimeException | Exception ex) { ex.unknown(); }
                try {} catch (RuntimeException | Exception | Missing ex) { ex.getMessage(); }
                try {} catch (Missing | Other ex) { int b = "bad"; ex.unknown(); }
                int x; int y = x;
            }
        }"#,
        ),
        ("D.java", "class D { int g() { return \"bad\"; } }"),
    ];
    for flags in [
        &[][..],
        &["--should-stop=at=PROCESS"],
        &["--should-stop=ifError=FLOW"],
        &["-XDcompilePolicy=byfile"],
        &["-XDcompilePolicy=simple"],
        &["-Xmaxerrs", "2"],
    ] {
        compare_diagnostics("missing-union-members", sources, flags);
    }
}
