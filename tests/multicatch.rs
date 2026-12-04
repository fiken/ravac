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
