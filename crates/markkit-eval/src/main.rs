// markkit-eval: mira eval study host.
//
// Advertises markkit's evals to the `mira` CLI over stdio:
//
//     mira list --study-bin markkit-eval
//     mira run --study-bin markkit-eval extract
//     mira run --study-bin markkit-eval extract --tag news --format html --out report.html
//
// The `#[eval]` wrappers live in the bin crate so their inventory registrations
// are guaranteed to link into this binary; the work is in
// `markkit_eval::mira_study`. See knowledge/operations/eval.md.

use markkit_eval::mira_study;
use mira::{Eval, eval};

// Heap stats for the `native` eval; counting is a relaxed atomic add, far
// below timer resolution, and only read inside `alloc::Snapshot` windows.
#[global_allocator]
static GLOBAL: markkit_eval::alloc::CountingAlloc = markkit_eval::alloc::CountingAlloc;

#[eval]
fn extract() -> Eval {
    mira_study::extract_eval()
}

#[eval]
fn pdf() -> Eval {
    markkit_eval::pdf::pdf_eval()
}

#[eval]
fn qa() -> Eval {
    markkit_eval::qa::qa_eval()
}

#[eval]
fn native() -> Eval {
    markkit_eval::speed::native_eval()
}

#[eval]
fn html_renderer() -> Eval {
    markkit_eval::speed::html_renderer_eval()
}

fn main() -> std::io::Result<()> {
    mira::Study::registered().serve_blocking()
}
