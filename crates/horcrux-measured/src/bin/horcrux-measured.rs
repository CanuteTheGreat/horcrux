fn main() {
    std::process::exit(horcrux_measured::cli::main_with(
        std::env::args().skip(1).collect(),
    ));
}
