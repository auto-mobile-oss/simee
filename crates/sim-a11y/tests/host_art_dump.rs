//! Research only (#4487): simee's own reader over the dumps an Activity on host ART wrote.
use simee_a11y::{A11yNode, uiautomator};

#[test]
fn an_activitys_dump_reads_as_a_devices_does() {
    let Ok(files) = std::env::var("HOST_ART_DUMPS") else { return };
    for file in files.split(':') {
        let root = uiautomator::parse(&std::fs::read_to_string(file).expect(file)).expect(file);
        println!("{file}");
        show(&root, 0);
        assert!(!root.children.is_empty(), "{file} is empty");
    }
}

fn show(n: &A11yNode, depth: usize) {
    println!("{:depth$}{:?} {:?} {:?} {:?}", "", n.role, n.label, n.bounds, n.actions, depth = depth * 2);
    n.children.iter().for_each(|c| show(c, depth + 1));
}
