use crate::Config;

#[test]
fn listeners_need_their_own_ports() {
    let err = |toml: &str| match toml.parse::<Config>().unwrap().validate() {
        Ok(()) => String::new(),
        Err(e) => e.to_string(),
    };
    // The health port where the gRPC port is.
    let clash = err("[app]\nport = 9465\n[health]\nenabled = true\n");
    assert!(
        clash.contains("health.port 9465 is also app.port: give each listener its own port"),
        "{clash}"
    );
    // A listener that doesn't run can't clash.
    assert_eq!(err("[app]\nport = 9465\n[health]\nport = 9465\n"), "");
    // Metrics on loopback and health on all addresses share 9464.
    let clash = err("[health]\nenabled = true\nport = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also health.port"),
        "{clash}"
    );
    let clash = err("[app]\nendpoint = \"::\"\nport = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also app.port"),
        "{clash}"
    );
    // Different addresses may share a port.
    assert_eq!(
        err(
            "[app]\nendpoint = \"10.0.0.5\"\n[health]\nenabled = true\nport = 9464\n[metrics]\nenabled = true\n"
        ),
        ""
    );
    assert_eq!(
        err(
            "[app]\nendpoint = \"0.0.0.0\"\nport = 9464\n[metrics]\nenabled = true\nendpoint = \"::1\"\n"
        ),
        ""
    );
    let clash = err(
        "[app]\nendpoint = \"apollo.internal\"\nport = 9464\n[health]\nenabled = true\nendpoint = \"Apollo.Internal\"\nport = 9464\n",
    );
    assert!(
        clash.contains("health.port 9464 is also app.port"),
        "{clash}"
    );

    // The agent port, where it runs, clashes like the others.
    let clash = err("[health]\nenabled = true\nagent_port = 9465\n");
    assert!(
        clash.contains("health.agent_port 9465 is also health.port"),
        "{clash}"
    );
    let clash = err("[app]\nport = 9466\n[health]\nenabled = true\nagent_port = 9466\n");
    assert!(
        clash.contains("health.agent_port 9466 is also app.port"),
        "{clash}"
    );
    let clash = err("[health]\nenabled = true\nagent_port = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also health.agent_port"),
        "{clash}"
    );
    assert_eq!(err("[health]\nenabled = true\nagent_port = 9466\n"), "");
    // Without [health] it doesn't run.
    assert_eq!(err("[app]\nport = 9466\n[health]\nagent_port = 9466\n"), "");

    // No port 0 (an agent_port of 0 is off).
    let zero = err("[app]\nport = 0\n[health]\nenabled = true\nport = 0\n");
    assert!(zero.contains("app.port must not be 0"), "{zero}");
    assert!(zero.contains("health.port must not be 0"), "{zero}");
    assert!(!zero.contains("is also"), "{zero}");
    assert!(!zero.contains("agent_port"), "{zero}");
}

#[test]
fn the_listeners_that_run_are_listed_for_the_start_to_resolve() {
    let cfg = "[app]\nendpoint = \"apollo.internal\"\nport = 8080\n[health]\n\
        enabled = true\nagent_port = 9466\n[metrics]\nenabled = true\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(
        cfg.listeners(),
        [
            ("app.port", "apollo.internal", 8080),
            ("health.port", "apollo.internal", 9465),
            ("health.agent_port", "apollo.internal", 9466),
            ("metrics.port", "127.0.0.1", 9464),
        ]
    );
    let off = "[health]\nagent_port = 9466\n".parse::<Config>().unwrap();
    assert_eq!(off.listeners().len(), 1, "only the gRPC port runs");
}
