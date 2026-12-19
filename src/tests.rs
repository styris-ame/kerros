use std::{borrow::Cow, marker::PhantomData};

use fjall::Slice;

use crate::{Key, SpaceKey, ToKeySlice};

pub struct Test<T: storekey::Encode + Key> {
    _marker: PhantomData<T>,
}

impl<T> Test<T>
where
    T: storekey::Encode + Key,
{
    pub fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}
impl<T> Test<T>
where
    T: storekey::Encode + Key,
{
    pub fn take_and_return_key(&self, key: impl ToKeySlice<T>) -> SpaceKey<T> {
        SpaceKey::new(key.to_slice())
    }
}

#[derive(storekey::Encode, storekey::BorrowDecode, SpaceKey)]
struct TestSpaceKey<'a> {
    version: u8,
    uuid: [u8; 16],
    path: Cow<'a, str>,
}
#[derive(storekey::Encode, storekey::BorrowDecode, SpaceKey)]
struct TestSpaceKeyOwned {
    version: u8,
    uuid: [u8; 16],
    path: String,
}

#[test]
fn test_storekey() {
    let database = Test::<TestSpaceKey>::new();

    let t = TestSpaceKey {
        version: 1,
        uuid: [0; 16],
        path: Cow::Owned("test/path".to_string()),
    };

    let key = database.take_and_return_key(t);
    let key = database.take_and_return_key(key);
    let _decoded = key.get();
}

#[test]
fn test_storekey_owned() {
    let database = Test::<TestSpaceKeyOwned>::new();

    let t = TestSpaceKeyOwned {
        version: 1,
        uuid: [0; 16],
        path: "test/path".to_string(),
    };

    let key = database.take_and_return_key(t);
    let key = database.take_and_return_key(key);
    let _decoded = key.get();
}

#[test]
fn a_key_that_doesnt_decode_panics_naming_its_type_and_bytes() {
    fn panic_message(slice: &[u8]) -> String {
        let panic = std::panic::catch_unwind(|| <TestSpaceKeyOwned as crate::KeySource<_>>::decode(slice))
            .err()
            .expect("it panics");
        *panic.downcast::<String>().expect("the message is formatted")
    }

    let message = panic_message(&[1, 2]);
    assert!(message.starts_with("Key decoding failed for kerros::tests::TestSpaceKeyOwned: "), "{message}");
    assert!(message.ends_with(" (key: 0102)"), "{message}");
    let message = panic_message(&[0xab; 300]);
    assert!(message.ends_with(&format!(" (key: {}… (300 bytes))", "ab".repeat(256))), "{message}");
}

#[test]
fn handed_out_keys_are_stored_under_the_scope_of_the_space_they_go_into() {
    use crate::SpaceKeyRef;

    // An id, then the body
    let stored = Slice::from(&[0, 5, 7, 8][..]);
    let key = SpaceKey::<[u8; 2]>::stored(stored.clone(), 2);
    assert_eq!(key.get(), [7, 8]);
    assert_eq!(key.get_slice(), &[7, 8]);
    assert_eq!(&*(&key).to_stored(&[0, 5]), &[0, 5, 7, 8]);
    assert_eq!(&*(&key).to_stored(&[0, 6]), &[0, 6, 7, 8]);
    assert_eq!(&*SpaceKeyRef::<[u8; 2]>::stored(&stored, 2).to_stored(&[]), &[7, 8]);
    assert_eq!(&*key.clone().to_slice(), &[7, 8]);
    assert_eq!(key, SpaceKey::new(Slice::from(&[7, 8][..])));

    let plain = SpaceKey::<[u8; 2]>::new(Slice::from(&[7, 8][..]));
    assert_eq!(&*(&plain).to_stored(&[1, 1]), &[1, 1, 7, 8]);
    assert_eq!(&*plain.to_stored(&[]), &[7, 8]);
    assert_eq!(&*[7u8, 8].to_stored(&[1, 1]), &[1, 1, 7, 8]);
    assert_eq!(&*"ab".to_stored(&[1, 1]), &[1, 1, b'a', b'b']);
}
