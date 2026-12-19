// The declarations the lock twin test locks two ways, by paths to consts and by literals, taking each lock's arguments
macro_rules! twin {
    (($($first:tt)*), ($($second:tt)*)) => {
        #[derive(kerros::Migration)]
        #[migration(group = twin)]
        #[locked($($first)*)]
        pub struct First {
            #[migration(to = "renamed")]
            notes: kerros::Rename<kerros::RkyvSpace<u32, u64>>,
        }

        #[derive(kerros::Migration)]
        #[migration(group = twin)]
        #[locked($($second)*)]
        pub struct Second {
            renamed: kerros::Discard<kerros::RkyvSpace<u32, u64>>,
        }
    };
}
