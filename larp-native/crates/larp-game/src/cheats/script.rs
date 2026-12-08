//! Script VM handler allowlist for the reviewed 1.0.2.1 executable. The prefix
//! includes the argc comparison and signed branch. The ID is an immediate in
//! the cold block, not something to query by invoking a native.

pub const DISPLACED: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30];

pub struct Binding {
    pub native: Native,
    pub entry: usize,
    pub argc: usize,
    pub prefix: &'static [u8],
    pub id_offset: usize,
    pub id: u64,
    pub pdata: usize,
    pub end: u32,
}

impl Binding {
    pub fn matches(&self, mut holds: impl FnMut(usize, &[u8]) -> bool) -> bool {
        holds(self.entry, self.prefix)
            && holds(self.entry + self.id_offset - 2, &[0x48, 0xb9])
            && holds(self.entry + self.id_offset, &self.id.to_le_bytes())
            && holds(self.pdata, &(self.entry as u32).to_le_bytes())
            && holds(self.pdata + 4, &self.end.to_le_bytes())
    }
}

macro_rules! manifest {
    ($( $name:ident: $entry:literal, $argc:literal, $prefix:literal, $delta:literal, $id:literal, $pdata:literal, $end:literal; )*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(usize)]
        pub enum Native { $( $name, )* }
        pub const HANDLERS: &[Binding] = &[ $( Binding { native: Native::$name, entry: $entry,
            argc: $argc, prefix: $prefix, id_offset: $delta, id: $id, pdata: $pdata, end: $end }, )* ];
    };
}

manifest! {
    Ped: 0x4504480, 0, b"\x56\x57\x53\x48\x83\xec\x30\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4c, 0x6471f11ff69d8a77, 0xae17244, 0x45044d9;
    Frame: 0x3e85700, 0, b"\x56\x48\x83\xec\x20\x83\x79\x10\x00\x48\x89\xce\x78\x14", 0x27, 0x030eff3e882056a7, 0xadd1cec, 0x3e85734;
    Thread: 0x4468ff0, 0, b"\x56\x57\x48\x83\xec\x28\x83\x79\x10\x00\x48\x89\xce\x78\x2b", 0x3f, 0x9410969faaada3cb, 0xae0f9cc, 0x446903c;
    Vehicle: 0x4bf5050, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x6a", 0x7e, 0xe5d157829f6b52fe, 0xae5e7a0, 0x4bf50db;
    Exists: 0x3c07510, 2, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x3c", 0x50, 0xd1f0e9882bd42914, 0xadb9968, 0x3c0756d;
    Coords: 0x3c09d00, 3, b"\x56\x57\x53\x48\x83\xec\x40\x83\x79\x10\x00\x48\x89\xce\x78\x4f", 0x64, 0x6c660bb25792a0f9, 0xadb9dc4, 0x3c09d71;
    Heading: 0x3c09ed0, 2, b"\x56\x48\x83\xec\x30\x83\x79\x10\x00\x48\x89\xce\x78\x5f", 0x72, 0x91d0aaf83dcf226a, 0xadb9df4, 0x3c09f4f;
    Collision: 0x4469e80, 2, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x32", 0x46, 0x9d5fcc36f5c8df0e, 0xae0fb94, 0x4469ed3;
    SetCoords: 0x3c13760, 9, b"\x56\x57\x48\x83\xec\x68\x83\x79\x10\x00\x48\x89\xcf\x78\x73", 0x87, 0xf9f5fd94f97bc258, 0xadbb000, 0x3c137f7;
    SetHeading: 0x3c13b80, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4b, 0xba3b9ae430d463f9, 0xadbb078, 0x3c13bd8;
    WaypointActive: 0x44c0de0, 0, b"\x56\x57\x48\x83\xec\x28\x83\x79\x10\x00\x48\x89\xce\x78\x2c", 0x40, 0x3954a11bdfd4e440, 0xae12d08, 0x44c0e2d;
    WaypointCoords: 0x44be440, 0, b"\x56\x57\x53\x48\x83\xec\x30\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4c, 0x3c0878c4d64cf2f8, 0xae1287c, 0x44be499;
    Ground: 0x3e85910, 4, b"\x56\x48\x83\xec\x30\x83\x79\x10\x00\x48\x89\xce\x78\x2d", 0x40, 0x9ce61954d5d63565, 0xadd1d40, 0x3e8595d;
    Loaded: 0x3c0ce60, 2, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x3c", 0x50, 0xad4630a3414e9ff6, 0xadba370, 0x3c0cebd;
    Inventory: 0x3e8a2d0, 2, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x3b", 0x4f, 0x5c09919cec2dcb5d, 0xadd252c, 0x3e8a32c;
    Guid: 0x3e8a200, 5, b"\x56\x57\x48\x83\xec\x28\x83\x79\x10\x00\x48\x89\xce\x78\x46", 0x5a, 0xe7a37576779202c1, 0xadd2514, 0x3e8a267;
    Item: 0x3e8a4b0, 4, b"\x56\x57\x48\x83\xec\x28\x83\x79\x10\x00\x48\x89\xce\x78\x39", 0x4d, 0x3b546f7668ff1710, 0xadd2568, 0x3e8a50a;
    Fixed: 0x4a93300, 2, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x32", 0x46, 0x562e51a9867eed7d, 0xae4f7dc, 0x4a93353;
    Engine: 0x4a93100, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4b, 0x74b9ab107423a466, 0xae4f7a0, 0x4a93158;
    Body: 0x4a91fd0, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4b, 0x0d73985faa33551b, 0xae4f578, 0x4a92028;
    Tank: 0x4a94170, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4b, 0x1c4136b3954d6e71, 0xae4f9a4, 0x4a941c8;
    Dirt: 0x4a92aa0, 3, b"\x56\x57\x48\x83\xec\x38\x83\x79\x10\x00\x48\x89\xce\x78\x37", 0x4b, 0x116ea2f58a73cb9f, 0xae4f6d4, 0x4a92af8;
}
