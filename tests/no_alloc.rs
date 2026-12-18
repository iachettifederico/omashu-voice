use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use omashu_voice::{dsp::{presets::Preset, VoiceChain}, params::Settings};

struct CountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING.with(|counting| {
            if counting.get() {
                ALLOCATIONS.with(|allocations| allocations.set(allocations.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const RATE: f32 = 48_000.0;

fn allocations_while(action: impl FnOnce()) -> usize {
    ALLOCATIONS.with(|allocations| allocations.set(0));
    COUNTING.with(|counting| counting.set(true));
    action();
    COUNTING.with(|counting| counting.set(false));
    ALLOCATIONS.with(|allocations| allocations.get())
}

#[test]
fn voice_chain_set_reset_and_process_allocate_nothing_after_warmup() {
    for block_size in [1, 64, 256, 1_024, 4_096] {
        let mut chain = VoiceChain::new(RATE);
        let input = vec![0.1; block_size];
        let mut output = vec![0.0; block_size];
        chain.set(&Settings::default());
        chain.process(&input, &mut output);

        for settings in Preset::ALL.into_iter().map(Preset::settings).chain(std::iter::once(Settings { robot: 1.0, ..Preset::Vader.settings() })) {
            let allocations = allocations_while(|| {
                chain.set(&settings);
                chain.reset();
                chain.process(&input, &mut output);
            });
            assert_eq!(allocations, 0, "{settings:?}, block size {block_size}");
        }
    }
}
