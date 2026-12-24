use super::*;
#[test_case]
fn embedded_controller_field_offset() {
    let mut aml = Namespace::default();
    aml.load_table(b"\x5b\x80ECRG\x03\x0a\x20\x0a\x10\x5b\x81\x0dECRG\x01\x00\x08STAT\x08\x14\x0b_STA\x00\xa4STAT").unwrap();
    let root = Vec::new();
    assert_eq!(
        aml.get(&root, *b"_STA", &|addr| (addr == 0x21).then_some(0x1f))
            .unwrap()
            .number(),
        Some(0x1f)
    );
    assert!(aml.get(&root, *b"_STA", &|_| None).is_none());
}
#[test_case]
fn acpi_battery_method_and_empty_bay() {
    for (sta, expected) in [(0x0f, 0), (0x1f, PRESENT | CHARGING | (50 << 8))] {
        let mut aml = Namespace::default();
        let mut stream = b"\x5b\x82\x00BATX\x08_HID\x0c\x41\xd0\x0c\x0a\x08_STA\x0a".to_vec();
        stream.push(sta);
        stream.extend_from_slice(b"\x08_BIF\x12\x07\x03\x00\x0a\x64\x0a\x50");
        stream.extend_from_slice(b"\x14\x10_BST\x00\xa4\x12\x08\x04\x0a\x02\x00\x0a\x28\x00");
        stream[2] = (stream.len() - 2) as u8;
        aml.load_table(stream.leak()).unwrap();
        let reader = Reader::from_namespace(aml).unwrap();
        for _ in 0..2 {
            assert_eq!(
                combine(reader.devices.iter().filter_map(|d| reader.sample(d))),
                expected
            );
        }
    }
}

#[test_case]
fn battery_aggregation() {
    let sample = |unit, remaining, full| Sample {
        flags: 1,
        capacity: Some((unit, remaining, full)),
    };
    assert_eq!(combine(core::iter::empty()), 0);
    assert_eq!(
        combine(
            [Sample {
                flags: 4,
                capacity: None
            }]
            .into_iter()
        ),
        PRESENT | CRITICAL | (255 << 8)
    );
    assert_eq!(
        combine([sample(0, 110, 100)].into_iter()),
        PRESENT | DISCHARGING | (100 << 8)
    );
    assert_eq!(
        combine([sample(0, 0, 100), sample(0, 300, 300)].into_iter()) >> 8,
        75
    );
    assert_eq!(
        combine([sample(0, 0, 100), sample(1, 300, 300)].into_iter()) >> 8,
        50
    );
}

#[test_case]
fn controller_resources() {
    assert!(
        Controller::parse(&[0x47, 1, 0x62, 0, 0x62, 0, 1, 1, 0x4b, 0x66, 0, 1, 0x79, 0]).is_some()
    );
    assert!(Controller::parse(&[0x47, 1, 0x62]).is_none());
}

#[test_case]
fn named_package_uses_live_controller_data() {
    let mut aml = Namespace::default();
    aml.load_table(b"\x5b\x80ECRG\x03\x0a\x20\x0a\x10\x5b\x81\x0bECRG\x01CAPA\x08")
        .unwrap();
    aml.load_table(b"\x08BSTA\x12\x06\x04\x01\x00\x00\x00")
        .unwrap();
    // Store (CAPA, Index (BSTA, 2)), Return (BSTA)
    aml.load_table(b"\x14\x18_BST\x00\x70CAPA\x88BSTA\x0a\x02\x00\xa4BSTA")
        .unwrap();
    for remaining in [40, 35] {
        let bst = aml
            .get(&Vec::new(), *b"_BST", &|addr| {
                (addr == 0x20).then_some(remaining)
            })
            .unwrap();
        assert_eq!(bst.field(2), Some(u64::from(remaining)));
    }
}

#[test_case]
fn malformed_or_recursive_aml_fails_closed() {
    let mut aml = Namespace::default();
    assert!(aml.load_table(b"\x5b\x82\xff").is_none());
    aml.load_table(b"\x14\x0b_STA\x00\xa4_STA").unwrap();
    assert!(aml.get(&Vec::new(), *b"_STA", &|_| None).is_none());
}

#[test_case]
fn ec_registration_enables_battery_status() {
    let mut aml = Namespace::default();
    // Unrelated region with a symbolic address must not end device discovery.
    aml.load_table(b"\x5b\x80GNVS\x00ADDR\x0a\x40\x08ECON\x00")
        .unwrap();
    // If (Arg0 == 3) { Store (Arg1, ECON) }
    aml.load_table(b"\x14\x12_REG\x02\xa0\x0b\x93\x68\x0a\x03\x70\x69ECON")
        .unwrap();
    aml.load_table(b"\x14\x12_STA\x00\xa0\x08ECON\xa4\x0a\x1f\xa4\x0a\x0f")
        .unwrap();
    let root = Vec::new();
    assert_eq!(
        aml.get(&root, *b"_STA", &|_| None).unwrap().number(),
        Some(15)
    );
    aml.connect_ec(&root, &|_| None).unwrap();
    assert_eq!(
        aml.get(&root, *b"_STA", &|_| None).unwrap().number(),
        Some(31)
    );
}

#[test_case]
fn serialized_status_reads_package_element() {
    let mut aml = Namespace::default();
    aml.load_table(b"\x5b\x01BMTX\x00\x08BPKG\x12\x04\x01\x0a\x1f")
        .unwrap();
    // Acquire, Store (DerefOf (Index (BPKG, Zero)), Local0), Release, Return.
    aml.load_table(
        b"\x14\x20_STA\x00\x5b\x23BMTX\xff\xff\x70\x83\x88BPKG\x00\x00\x60\x5b\x27BMTX\xa4\x60",
    )
    .unwrap();
    assert_eq!(
        aml.get(&Vec::new(), *b"_STA", &|_| None).unwrap().number(),
        Some(31)
    );
}

#[test_case]
fn presence_is_separate_from_status_availability() {
    for (sta, expected) in [(0x0f, 0), (0x1f, PRESENT | STATUS_UNAVAILABLE | (255 << 8))] {
        let mut aml = Namespace::default();
        let mut data = b"\x5b\x82\x16BATX\x08_HID\x0c\x41\xd0\x0c\x0a\x08_STA\x0a".to_vec();
        data.push(sta);
        aml.load_table(data.leak()).unwrap();
        let reader = Reader::from_namespace(aml).unwrap();
        assert_eq!(
            combine(reader.devices.iter().filter_map(|d| reader.sample(d))),
            expected
        );
    }
}
