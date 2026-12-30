//! `markkit`: the long name of the `mk` command. Same program; kept so the
//! product name works as a command too. Usage text follows argv[0].

#[tokio::main]
async fn main() {
    let code = markkit_cli::run(std::env::args_os(), &markkit_cli::NativeHost).await;
    std::process::exit(code);
}
