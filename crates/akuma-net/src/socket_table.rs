//! Fixed socket slots shared between transports. The backend owns the payload and synchronization.

// Use an explicit zero tag so vacant tables with large socket buffers start in BSS.
#[repr(u8)]
enum Slot<T> {
    Vacant = 0,
    Open(T) = 1,
}

pub struct SocketTable<T, const N: usize> {
    slots: [Slot<T>; N],
}

impl<T, const N: usize> SocketTable<T, N> {
    pub const EMPTY: Self = Self { slots: [const { Slot::Vacant }; N] };

    /// Installs a socket in the first vacant slot.
    pub fn insert(&mut self, socket: T) -> Option<usize> {
        let index = self.slots.iter().position(|slot| matches!(slot, Slot::Vacant))?;
        self.slots[index] = Slot::Open(socket);
        Some(index)
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&T> {
        match self.slots.get(index)? {
            Slot::Open(socket) => Some(socket),
            Slot::Vacant => None,
        }
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        match self.slots.get_mut(index)? {
            Slot::Open(socket) => Some(socket),
            Slot::Vacant => None,
        }
    }

    pub fn remove(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = Slot::Vacant;
        }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.slots.iter().filter(|slot| matches!(slot, Slot::Open(_))).count()
    }

    #[cfg(feature = "smoltcp")]
    pub(crate) fn take(&mut self, index: usize) -> Option<T> {
        match core::mem::replace(self.slots.get_mut(index)?, Slot::Vacant) {
            Slot::Open(socket) => Some(socket),
            Slot::Vacant => None,
        }
    }

    #[cfg(feature = "smoltcp")]
    pub(crate) fn put(&mut self, index: usize, socket: T) {
        self.slots[index] = Slot::Open(socket);
    }

    #[cfg(feature = "smoltcp")]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &T)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| match slot {
            Slot::Open(socket) => Some((index, socket)),
            Slot::Vacant => None,
        })
    }

    #[cfg(feature = "smoltcp")]
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.slots.iter_mut().filter_map(|slot| match slot {
            Slot::Open(socket) => Some(socket),
            Slot::Vacant => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SocketTable;

    #[test]
    fn vacant_slots_are_reused_without_renumbering_live_sockets() {
        let mut table = SocketTable::<u8, 2>::EMPTY;
        assert_eq!(table.insert(10), Some(0));
        assert_eq!(table.insert(20), Some(1));
        assert_eq!(table.insert(30), None);
        table.remove(0);
        assert_eq!(table.get(0), None);
        assert_eq!(table.insert(30), Some(0));
        assert_eq!(table.get(1), Some(&20));
    }
}
