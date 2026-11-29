//! The fixed Argon2id profile used by SaeOS shadow records (RFC 9106).

use super::blake2b::Blake2b;
use super::secret::{SecretArray, wipe};
use alloc::vec::Vec;

pub(super) const MEMORY_KIB: usize = 19_456;
pub(super) const PASSES: usize = 2;
pub(super) const LANES: usize = 1;
pub(super) const VERSION: u32 = 19;
pub(super) const TAG_BYTES: usize = 32;

const ARGON2ID: u32 = 2;
const SLICES: usize = 4;
const SEGMENT_BLOCKS: usize = MEMORY_KIB / SLICES;
const WORDS_PER_BLOCK: usize = 128;
const BLOCK_BYTES: usize = WORDS_PER_BLOCK * 8;
type Block = [u64; WORDS_PER_BLOCK];

struct Workspace(Vec<Block>);

impl Workspace {
    fn allocate() -> Option<Self> {
        let mut memory = Vec::new();
        memory.try_reserve_exact(MEMORY_KIB).ok()?;
        memory.resize(MEMORY_KIB, [0; WORDS_PER_BLOCK]);
        Some(Self(memory))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        wipe(self.0.as_flattened_mut());
    }
}

pub(super) fn derive(password: &[u8], salt: &[u8], output: &mut [u8; TAG_BYTES]) -> Option<()> {
    let mut workspace = Workspace::allocate()?;
    let mut permutation = SecretArray([0; WORDS_PER_BLOCK]);
    let mut column = SecretArray([0; 16]);
    let mut serialized = SecretArray([0; BLOCK_BYTES]);
    initialize(&mut workspace.0, password, salt, &mut serialized.0);

    for pass in 0..PASSES {
        for slice in 0..SLICES {
            fill_segment(
                &mut workspace.0,
                pass,
                slice,
                &mut permutation.0,
                &mut column.0,
            );
        }
    }

    // There is just one lane, so its last block is the final block.
    for (bytes, word) in serialized
        .0
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(&workspace.0[MEMORY_KIB - 1])
    {
        *bytes = word.to_le_bytes();
    }
    expand(&serialized.0, output);
    Some(())
}

fn initialize(
    memory: &mut [Block],
    password: &[u8],
    salt: &[u8],
    serialized: &mut [u8; BLOCK_BYTES],
) {
    let mut seed = SecretArray([0; 72]);
    let mut initial = Blake2b::new(64);
    for parameter in [
        LANES as u32,
        TAG_BYTES as u32,
        MEMORY_KIB as u32,
        PASSES as u32,
        VERSION,
        ARGON2ID,
        password.len() as u32,
    ] {
        initial.update(&parameter.to_le_bytes());
    }
    initial.update(password);
    initial.update(&(salt.len() as u32).to_le_bytes());
    initial.update(salt);
    initial.update(&[0; 8]); // Zero-length secret and associated data.
    initial.finish(&mut seed.0[..64]);
    drop(initial);

    // seed[68..72] is the lane number, zero for both of these blocks.
    for (index, block) in memory[..2].iter_mut().enumerate() {
        seed.0[64..68].copy_from_slice(&(index as u32).to_le_bytes());
        expand(&seed.0, serialized);
        for (word, bytes) in block.iter_mut().zip(serialized.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }
    }
}

/// H' prefixes the digest size and uses BLAKE2b to expand the initial blocks.
fn expand(input: &[u8], output: &mut [u8]) {
    let mut hash = Blake2b::new(output.len().min(64));
    hash.update(&(output.len() as u32).to_le_bytes());
    hash.update(input);
    if output.len() <= 64 {
        hash.finish(output);
        return;
    }

    let mut chain = SecretArray([0; 64]);
    hash.finish(&mut chain.0);
    let prefix_bytes = (output.len().div_ceil(32) - 2) * 32;
    let (prefix, tail) = output.split_at_mut(prefix_bytes);
    for (index, chunk) in prefix.as_chunks_mut::<32>().0.iter_mut().enumerate() {
        if index != 0 {
            let mut next = Blake2b::new(64);
            next.update(&chain.0);
            next.finish(&mut chain.0);
        }
        chunk.copy_from_slice(&chain.0[..32]);
    }
    let mut last = Blake2b::new(tail.len());
    last.update(&chain.0);
    last.finish(tail);
}

fn fill_segment(
    memory: &mut [Block],
    pass: usize,
    slice: usize,
    permutation: &mut Block,
    column: &mut [u64; 16],
) {
    let start = if pass == 0 && slice == 0 { 2 } else { 0 };
    let independent = pass == 0 && slice < 2;
    let mut addresses = [0; WORDS_PER_BLOCK];

    for offset in start..SEGMENT_BLOCKS {
        let current = slice * SEGMENT_BLOCKS + offset;
        let previous = (current + MEMORY_KIB - 1) % MEMORY_KIB;
        let index_word = if independent {
            if offset == start || offset % WORDS_PER_BLOCK == 0 {
                addresses.fill(0);
                addresses[..7].copy_from_slice(&[
                    pass as u64,
                    0, // Lane
                    slice as u64,
                    MEMORY_KIB as u64,
                    PASSES as u64,
                    u64::from(ARGON2ID),
                    (offset / WORDS_PER_BLOCK + 1) as u64,
                ]);
                for _ in 0..2 {
                    permutation.copy_from_slice(&addresses);
                    permute(permutation, column);
                    for (word, mixed) in addresses.iter_mut().zip(permutation.iter()) {
                        *word ^= mixed;
                    }
                }
            }
            addresses[offset % WORDS_PER_BLOCK]
        } else {
            memory[previous][0]
        };
        let reference = reference_index(pass, slice, offset, index_word as u32);

        // G permutes the XOR of the two inputs and XORs it into that same
        // value. Passes after the first also XOR the old destination block.
        for (index, word) in permutation.iter_mut().enumerate() {
            *word = memory[previous][index] ^ memory[reference][index];
        }
        if pass == 0 {
            memory[current].copy_from_slice(permutation);
        } else {
            for (word, input) in memory[current].iter_mut().zip(permutation.iter()) {
                *word ^= input;
            }
        }
        permute(permutation, column);
        for (word, mixed) in memory[current].iter_mut().zip(permutation.iter()) {
            *word ^= mixed;
        }
    }
}

fn reference_index(pass: usize, slice: usize, offset: usize, pseudorandom: u32) -> usize {
    // In a single lane, the window ends just before the previous block.
    // After the first pass the window starts at the next segment and wraps.
    let (start, length) = if pass == 0 {
        (0, slice * SEGMENT_BLOCKS + offset - 1)
    } else {
        (
            (slice + 1) * SEGMENT_BLOCKS,
            MEMORY_KIB - SEGMENT_BLOCKS + offset - 1,
        )
    };
    let index = u64::from(pseudorandom);
    let squared = (index * index) >> 32;
    let displacement = ((length as u64 * squared) >> 32) as usize;
    (start + length - 1 - displacement) % MEMORY_KIB
}

fn permute(block: &mut Block, column: &mut [u64; 16]) {
    for row in block.as_chunks_mut::<16>().0 {
        round(row);
    }

    // The 8x8 matrix cells are pairs of 64-bit words.
    for col in 0..8 {
        for (row, words) in block.as_chunks::<16>().0.iter().enumerate() {
            column[2 * row..2 * row + 2].copy_from_slice(&words[2 * col..2 * col + 2]);
        }
        round(column);
        for (row, words) in block.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            words[2 * col..2 * col + 2].copy_from_slice(&column[2 * row..2 * row + 2]);
        }
    }
}

#[inline]
fn round(state: &mut [u64; 16]) {
    mix(state, [0, 4, 8, 12]);
    mix(state, [1, 5, 9, 13]);
    mix(state, [2, 6, 10, 14]);
    mix(state, [3, 7, 11, 15]);
    mix(state, [0, 5, 10, 15]);
    mix(state, [1, 6, 11, 12]);
    mix(state, [2, 7, 8, 13]);
    mix(state, [3, 4, 9, 14]);
}

#[inline]
fn mix(state: &mut [u64; 16], [a, b, c, d]: [usize; 4]) {
    state[a] = multiply_add(state[a], state[b]);
    state[d] = (state[d] ^ state[a]).rotate_right(32);
    state[c] = multiply_add(state[c], state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(24);
    state[a] = multiply_add(state[a], state[b]);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = multiply_add(state[c], state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(63);
}

#[inline]
fn multiply_add(a: u64, b: u64) -> u64 {
    let product = u64::from(a as u32) * u64::from(b as u32);
    a.wrapping_add(b).wrapping_add(product.wrapping_mul(2))
}
