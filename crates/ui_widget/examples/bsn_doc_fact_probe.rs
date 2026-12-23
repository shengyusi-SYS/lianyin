//! Compile-only evidence for the Bevy 0.20 BSN documentation audit.
//!
//! This example checks syntax and trait/API boundaries against the workspace's
//! locked Bevy fork. It does not claim visual or runtime integration coverage.

use bevy::prelude::*;
use bevy::scene::SpawnSceneError;

// SNIP-REF-002, SNIP-CREATE-001, SNIP-WEB-003/004 (corrected form)
#[derive(Component, FromTemplate)]
#[allow(dead_code)]
struct Position {
    x: i32,
    y: i32,
}

// SNIP-REF-005, SNIP-CREATE-004
#[derive(Component, FromTemplate)]
#[allow(dead_code)]
struct ContentBinding {
    target: Entity,
}

#[derive(Component, Default, Clone)]
struct Item;

fn base_position() -> impl Scene {
    bsn! {
        Position { x: 1, y: 2 }
    }
}

// SNIP-CREATE-005, SNIP-WEB-009/011
fn conditional_items(show_extra: bool) -> impl SceneList {
    let extra = show_extra.then(|| bsn! { Item });
    let rows = (0..2).map(|_| bsn! { Item }).collect::<Vec<_>>();

    bsn_list! {
        {extra}
        --
        {rows}
    }
}

// SNIP-REF-003, SNIP-WEB-007, and corrected/equivalent forms of
// SNIP-WEB-006/008 (the original blocks are source-contradicted).
fn panel(content: impl SceneList) -> impl Scene {
    bsn! {
        @base_position()
        Position { x: 10 }
        ContentBinding { target: #Content }
        Children [
            #Content
            --
            {content}
        ]
    }
}

// SNIP-REF-004, SNIP-CREATE-002/003, SNIP-WEB-005 (corrected form)
#[derive(SceneComponent, Default, Clone)]
#[scene(CardProps)]
struct Card;

struct CardProps {
    body: Box<dyn SceneList>,
}

impl Default for CardProps {
    fn default() -> Self {
        Self {
            body: Box::new(bsn_list! {}),
        }
    }
}

impl Card {
    fn scene(props: CardProps) -> impl Scene {
        bsn! {
            Children [
                {props.body}
            ]
        }
    }
}

// SNIP-CREATE-008 and the apply_scene boundary missing from the initial manual.
fn compile_probe(world: &mut World) -> Result<(), SpawnSceneError> {
    let root = world.spawn_scene(panel(conditional_items(true)))?.id();
    world.entity_mut(root).apply_scene(bsn! { Position { y: 20 } })?;
    let body: Box<dyn SceneList> = Box::new(conditional_items(false));
    world.spawn_scene(bsn! {
        @Card {
            @body: body
        }
    })?;
    Ok(())
}

fn main() {
    let _ = compile_probe;
}
