use super::*;

#[test]
fn parses_docker_ps_output() {
    let output = "065b131ecb71\tlocalstack\tlocalstack/localstack-pro:3\n\
                  294ca4f844d6\tbackend-redis-1\tredis:7-alpine\n\n";
    let containers = parse_ps_output(output, false);
    assert_eq!(
        containers,
        vec![
            RunningContainer {
                id: "065b131ecb71".into(),
                name: "localstack".into(),
                image: "localstack/localstack-pro:3".into(),
                use_podman: false,
            },
            RunningContainer {
                id: "294ca4f844d6".into(),
                name: "backend-redis-1".into(),
                image: "redis:7-alpine".into(),
                use_podman: false,
            },
        ]
    );
}

#[test]
fn parses_bracketed_podman_names_and_missing_name() {
    let containers = parse_ps_output("abc123\t[web proxy]\tnginx\ndef456\t\talpine\n", true);
    assert_eq!(containers[0].name, "web");
    assert_eq!(containers[1].name, "def456");
    assert!(containers.iter().all(|container| container.use_podman));
}

#[test]
fn merge_drops_docker_shim_duplicates() {
    let podman = parse_ps_output("0123456789abcdef\tweb\tnginx\n", true);
    let docker = parse_ps_output(
        "0123456789ab\tweb\tnginx\nfedcba987654\tdb\tpostgres\n",
        false,
    );
    let merged = merge_containers(vec![podman, docker]);
    assert_eq!(merged.len(), 2);
    assert!(merged[0].use_podman);
    assert_eq!(merged[1].name, "db");
}

#[test]
fn starting_dir_prefers_working_dir_then_home() {
    assert_eq!(choose_starting_dir("/app", "/root"), "/app");
    assert_eq!(choose_starting_dir("/", "/home/dev"), "/home/dev");
    assert_eq!(choose_starting_dir("", "/root\n"), "/root");
    assert_eq!(choose_starting_dir("", ""), "/");
}
