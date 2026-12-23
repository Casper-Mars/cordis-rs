use cordis_plugin_manager::{
    check_api_compatibility, ApiRange, Error, HostApiVersion, PluginVersion,
};

#[test]
fn api_range_matches_host_within_window() {
    let range = ApiRange::parse(">=0.2 <0.3").unwrap();
    for host in ["0.2.0", "0.2.9"] {
        assert!(check_api_compatibility(&range, &HostApiVersion::parse(host).unwrap()).is_ok());
    }
}

#[test]
fn api_range_rejects_outside_window() {
    let range = ApiRange::parse(">=0.2 <0.3").unwrap();
    for host in ["0.1.9", "0.3.0", "1.0.0"] {
        let err = check_api_compatibility(&range, &HostApiVersion::parse(host).unwrap())
            .expect_err("窗口外宿主 API 版本应被拒绝");
        assert!(matches!(err, Error::ApiIncompatible { .. }));
    }
}

#[test]
fn plugin_version_is_independent_of_api_range() {
    // 插件自身版本 1.2.0 与宿主插件 API 0.2.0 是两条轴，互不参与对方判定。
    let plugin = PluginVersion::parse("1.2.0").unwrap();
    assert_eq!(plugin.0.to_string(), "1.2.0");
    let range = ApiRange::parse(">=0.2 <0.3").unwrap();
    let host = HostApiVersion::parse("0.2.0").unwrap();
    assert!(check_api_compatibility(&range, &host).is_ok());

    // 反向证明：插件自身版本落在 API 窗口内，也不能替代 API 兼容性。
    let plugin = PluginVersion::parse("0.2.0").unwrap();
    assert_eq!(plugin.0.to_string(), "0.2.0");
    let strict_range = ApiRange::parse(">=1.0 <2.0").unwrap();
    assert!(matches!(
        check_api_compatibility(&strict_range, &host),
        Err(Error::ApiIncompatible { .. })
    ));
}

#[test]
fn space_separated_range_is_normalized() {
    for text in [">=0.2 <0.3", ">=0.2, <0.3", ">= 0.2 < 0.3", ">= 0.2, < 0.3"] {
        let range = ApiRange::parse(text).unwrap();
        assert!(check_api_compatibility(&range, &HostApiVersion::parse("0.2.0").unwrap()).is_ok());
        assert!(check_api_compatibility(&range, &HostApiVersion::parse("0.2.9").unwrap()).is_ok());
        assert!(matches!(
            check_api_compatibility(&range, &HostApiVersion::parse("0.3.0").unwrap()),
            Err(Error::ApiIncompatible { .. })
        ));
    }
}

#[test]
fn prerelease_semantics_are_locked() {
    // semver 默认：比较器未带 pre-release 时不匹配任何 pre-release 宿主版本。
    let range = ApiRange::parse(">=0.2 <0.3").unwrap();
    assert!(matches!(
        check_api_compatibility(&range, &HostApiVersion::parse("0.2.0-alpha.1").unwrap()),
        Err(Error::ApiIncompatible { .. })
    ));
    // 比较器显式带 pre-release 时，同段 pre-release 可以匹配。
    let pre_range = ApiRange::parse(">=0.2.0-alpha <0.3").unwrap();
    assert!(
        check_api_compatibility(&pre_range, &HostApiVersion::parse("0.2.0-alpha.1").unwrap())
            .is_ok()
    );
    // pre-release 版本轴自身也按 semver 解析。
    assert_eq!(
        PluginVersion::parse("1.2.0-rc.1").unwrap().0.to_string(),
        "1.2.0-rc.1"
    );
}

#[test]
fn malformed_axes_report_version_error() {
    assert!(matches!(
        PluginVersion::parse("1.2"),
        Err(Error::Version(_))
    ));
    assert!(matches!(ApiRange::parse("???"), Err(Error::Version(_))));
    assert!(matches!(ApiRange::parse(""), Err(Error::Version(_))));
    assert!(matches!(ApiRange::parse("   "), Err(Error::Version(_))));
    for bad in [">=0.2,", ", <0.3", ">=0.2,, <0.3"] {
        assert!(
            matches!(ApiRange::parse(bad), Err(Error::Version(_))),
            "应拒绝空比较器：{bad}"
        );
    }
    assert!(matches!(
        HostApiVersion::parse("0.2"),
        Err(Error::Version(_))
    ));
}
