// unused::f() is only mentioned in a comment, which is not code.
use used::f;

#[gen_derive::f]
fn main() {
    f();
    renamed::f();
    mdh::f();
    dup::f();
    feat::f();
    base::f();
}
