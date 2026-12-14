use super::*;

#[test]
fn addresses_the_wrapper_the_way_the_host_can_run_it() {
    let android_dir = Path::new("/projects/app/android");
    let wrapper = gradle_wrapper(android_dir);
    if cfg!(target_os = "windows") {
        assert!(
            wrapper.ends_with("gradlew.bat"),
            "Windows runs the batch wrapper, not the shell script: {wrapper}",
        );
        assert!(
            Path::new(&wrapper).is_absolute(),
            "cmd.exe has no `./` convention, so the wrapper needs a full path: {wrapper}",
        );
    } else {
        assert_eq!(wrapper, "./gradlew");
    }
}
