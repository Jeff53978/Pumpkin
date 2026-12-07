use std::collections::BTreeMap;
use std::fs;

use proc_macro2::TokenStream;
use quote::quote;
use serde::Deserialize;

#[derive(Deserialize)]
struct LightOcclusion {
    /// 16x16 face masks, bit `v * 16 + u`, as four `u64` strings.
    faces: Vec<[String; 4]>,
    /// `[state id, face index per direction in 3D data order]`.
    states: Vec<[u32; 7]>,
}

#[derive(Deserialize)]
struct Blocks {
    blocks: Vec<BlockEntry>,
}

#[derive(Deserialize)]
struct BlockEntry {
    states: Vec<StateEntry>,
}

#[derive(Deserialize)]
struct StateEntry {
    id: u16,
}

pub fn build() -> TokenStream {
    let data: LightOcclusion =
        serde_json::from_str(&fs::read_to_string("../../assets/light_occlusion.json").unwrap())
            .expect("Failed to parse light_occlusion.json");
    let blocks: Blocks =
        serde_json::from_str(&fs::read_to_string("../../assets/blocks.json").unwrap())
            .expect("Failed to parse blocks.json");
    let state_count = blocks
        .blocks
        .iter()
        .flat_map(|block| &block.states)
        .map(|state| usize::from(state.id) + 1)
        .max()
        .unwrap_or(0);

    let faces = data.faces.iter().map(|face| {
        let words = face
            .iter()
            .map(|word| word.parse::<u64>().expect("Invalid face mask"));
        quote! { [#(#words),*] }
    });

    // Index 0 is "no shape", so states that don't use their shape cost a single byte.
    let mut shapes: BTreeMap<[u32; 6], u8> = BTreeMap::new();
    let mut shape_list: Vec<[u32; 6]> = vec![[0; 6]];
    let mut by_state = vec![0u8; state_count];
    for entry in &data.states {
        let faces: [u32; 6] = entry[1..].try_into().expect("Six faces");
        let index = *shapes.entry(faces).or_insert_with(|| {
            shape_list.push(faces);
            u8::try_from(shape_list.len() - 1).expect("Too many light occlusion shapes")
        });
        by_state[entry[0] as usize] = index;
    }
    let shape_tokens = shape_list.iter().map(|faces| {
        let faces = faces.iter().map(|&face| face as u8);
        quote! { [#(#faces),*] }
    });
    let face_count = data.faces.len();
    let shape_count = shape_list.len();

    quote! {
        use crate::BlockStateId;

        /// Face masks of vanilla `BlockState.getFaceOcclusionShape`: 16x16 cells, bit
        /// `v * 16 + u`, with `u, v` the face's x/z, x/y or z/y.
        static FACES: [[u64; 4]; #face_count] = [#(#faces),*];
        /// Face index per direction in `Direction.get3DDataValue` order.
        static SHAPES: [[u8; 6]; #shape_count] = [#(#shape_tokens),*];
        /// Shape per block state; 0 for states that don't `useShapeForLightOcclusion`.
        static BY_STATE: [u8; #state_count] = [#(#by_state),*];

        const EMPTY_FACE: [u64; 4] = [0; 4];

        /// Vanilla `LightEngine.isEmptyShape`: the state doesn't use its shape for light.
        #[must_use]
        pub fn is_empty_light_shape(state: BlockStateId) -> bool {
            BY_STATE.get(usize::from(state.as_u16())).is_none_or(|&shape| shape == 0)
        }

        /// Vanilla `LightEngine.getOcclusionShape`: the face of `state` on side `direction`
        /// (a `Direction.get3DDataValue`), empty for states that don't use their shape.
        #[must_use]
        pub fn light_occlusion_face(state: BlockStateId, direction: usize) -> &'static [u64; 4] {
            match BY_STATE.get(usize::from(state.as_u16())) {
                Some(&shape) if shape != 0 => &FACES[SHAPES[shape as usize][direction] as usize],
                _ => &EMPTY_FACE,
            }
        }

        /// Vanilla `Shapes.faceShapeOccludes`: together the two faces cover the whole side.
        #[must_use]
        pub fn face_shape_occludes(a: &[u64; 4], b: &[u64; 4]) -> bool {
            a.iter().zip(b).all(|(a, b)| a | b == u64::MAX)
        }
    }
}
