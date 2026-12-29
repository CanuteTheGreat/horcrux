//! CI reads the actual clap tree, including flattened areas registered by build.rs.
#[cfg(test)]
mod tests {
    use clap::{Command, CommandFactory};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    fn visit(cmd: &Command, prefix: &str, tree: &mut BTreeMap<String, Value>) {
        for child in cmd
            .get_subcommands()
            .filter(|c| !c.is_hide_set() && c.get_name() != "help")
        {
            let name = format!("{prefix} {}", child.get_name());
            let mut args = BTreeMap::new();
            for arg in child
                .get_arguments()
                .filter(|a| !a.is_hide_set() && a.get_id() != "help" && a.get_id() != "version")
            {
                let key = arg.get_long().unwrap_or(arg.get_id().as_str());
                let values: Vec<_> = arg
                    .get_possible_values()
                    .iter()
                    .map(|v| v.get_name().to_owned())
                    .collect();
                let defaults: Vec<_> = arg
                    .get_default_values()
                    .iter()
                    .map(|s| s.to_string_lossy())
                    .collect();
                args.insert(key, json!({"values":values,"defaults":defaults,"required":arg.is_required_set(),"text":arg.get_help().map(ToString::to_string)}));
            }
            tree.insert(name.clone(),json!({"args":args,"leaf":!child.has_subcommands(),"text":child.get_about().map(ToString::to_string)}));
            visit(child, &name, tree);
        }
    }

    #[test]
    fn feature_tree() {
        let Some(file) = std::env::var_os("HORCRUX_FEATURE_TREE") else {
            return;
        };
        let mut cmd = crate::Cli::command();
        cmd.build();
        let mut tree = BTreeMap::new();
        visit(&cmd, "horcrux", &mut tree);
        std::fs::write(file, serde_json::to_vec_pretty(&tree).unwrap()).unwrap();
    }
}
