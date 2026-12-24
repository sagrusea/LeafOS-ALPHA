use x86::io::{inb, outb};
pub(super) struct Controller {
    data: u16,
    command: u16,
}
impl Controller {
    // PNP0C09 lists the data port first and the command/status port second.
    pub(super) fn parse(mut bytes: &[u8]) -> Option<Self> {
        let mut data = None;
        while let Some((&tag, rest)) = bytes.split_first() {
            if tag & 128 != 0 {
                let len = u16::from_le_bytes(rest.get(..2)?.try_into().ok()?) as usize;
                bytes = rest.get(2 + len..)?;
                continue;
            }
            let len = (tag & 7) as usize;
            let item = rest.get(..len)?;
            bytes = rest.get(len..)?;
            let port = match tag {
                0x47 if item[6] == 1 => u16::from_le_bytes([item[1], item[2]]),
                0x4b if item[2] == 1 => u16::from_le_bytes([item[0], item[1]]),
                0x79 => break,
                _ => continue,
            };
            if port == 0 {
                return None;
            }
            if let Some(data) = data {
                return (data != port).then_some(Self {
                    data,
                    command: port,
                });
            }
            data = Some(port);
        }
        None
    }

    fn wait(&self, mask: u8, expected: u8) -> Option<()> {
        for _ in 0..10000 {
            if unsafe { inb(self.command) } & mask == expected {
                return Some(());
            }
            core::hint::spin_loop();
        }
        None
    }
    pub(super) fn read(&self, address: u8) -> Option<u8> {
        self.wait(3, 0)?;
        unsafe { outb(self.command, 0x80) }
        self.wait(2, 0)?;
        unsafe { outb(self.data, address) }
        self.wait(1, 1)?;
        Some(unsafe { inb(self.data) })
    }
}
