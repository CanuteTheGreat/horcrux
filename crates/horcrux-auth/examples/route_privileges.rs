//! Resolve the same method/path pairs as the RBAC middleware.
use horcrux_auth::auth::privileges::requirement;
use std::io::{self, BufRead};

fn main() {
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let (method, path) = line.split_once(' ').unwrap();
        println!("{:?}", requirement(method, path));
    }
}
