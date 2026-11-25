#![allow(dead_code)]

use egui::{Color32, RichText};
use nalgebra::{Matrix4, UnitQuaternion, Vector3, Vector4};
use serde::{Deserialize, Serialize};

use crate::{component_downcast_mut, component_impl_default, component_impl_no_update_instance, console_error, helper::{math::{extract_rotation_quat_from_transform, extract_translation_from_transform}, option_or_id::OptionOrId}, state::{scene::{components::{animation::AnimationLayerType, component::{Component, ComponentBase}, joint::{Joint, JointLayeredTransformData, JointTransformationData}}, node::{Node, NodeItem}, scene::Scene}, state::InputOutput}};
use crate::state::scene::exporter::serialization_helper;

// how the end joint (a hand, a foot) is turned once the chain reaches the target
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum IkEndRotation
{
    Follow, // keeps its turn relative to the joint above (turns along with the forearm)
    Keep, // keeps the world turn the clips gave it
    Target, // takes the target node's world turn
}

// Bends a chain of three joints (upper arm, forearm, hand / thigh, shin, foot) so the end joint reaches a target, on top of the clips.
// Goes on the node with the animations, after them: each frame it reads the animated pose and adds an override layer to the
// two (three) joints. The middle joint bends where the clips bend it, the pole takes over as the upper joint lines up with the target.
#[derive(Serialize, Deserialize)]
pub struct TwoBoneIk
{
    base: ComponentBase,

    #[serde(serialize_with = "serialization_helper::serialize_node", deserialize_with = "serialization_helper::deserialize_node")]
    pub end_joint: OptionOrId<NodeItem>, // the hand / foot: its parent and grandparent bend

    #[serde(serialize_with = "serialization_helper::serialize_node", deserialize_with = "serialization_helper::deserialize_node")]
    pub target: OptionOrId<NodeItem>, // where the end joint goes - none: target_position in world space

    pub target_position: Vector3<f32>, // world space without a target node, else in the target node's space
    pub weight: f32, // 0: the clips alone, 1: on the target
    pub end_rotation: IkEndRotation,
    pub pole: Vector3<f32>, // the root node's space: where the middle joint bends to if the clips' pose does not say (upper joint in line with the target)
}

impl TwoBoneIk
{
    pub fn new(name: &str, end_joint: Option<NodeItem>, target: Option<NodeItem>) -> TwoBoneIk
    {
        TwoBoneIk
        {
            base: ComponentBase::new(name.to_string(), "Two Bone IK".to_string(), "🦾".to_string()),
            end_joint: end_joint.map_or(OptionOrId::None, OptionOrId::Some),
            target: target.map_or(OptionOrId::None, OptionOrId::Some),
            target_position: Vector3::zeros(),
            weight: 1.0,
            end_rotation: IkEndRotation::Keep,
            pole: Vector3::new(0.0, -1.0, 0.0),
        }
    }

    pub fn new_empty(name: &str) -> TwoBoneIk
    {
        Self::new(name, None, None)
    }

    // where the target is this frame (world) and its turn
    fn goal(&self) -> Option<(Vector3<f32>, Option<UnitQuaternion<f32>>)>
    {
        match self.target.as_ref()
        {
            Some(target) =>
            {
                let m = target.read().unwrap().get_full_transform();
                let p = m * Vector4::new(self.target_position.x, self.target_position.y, self.target_position.z, 1.0);
                Some((p.xyz(), Some(extract_rotation_quat_from_transform(&m))))
            }
            None if self.target.is_ref() => None,
            None => Some((self.target_position, None)),
        }
    }

    fn solve(&self, end: &NodeItem, frame: u64)
    {
        let Some(mid) = end.read().unwrap().parent.as_ref().cloned() else { return; };
        let Some(root) = mid.read().unwrap().parent.as_ref().cloned() else { return; };
        let above = root.read().unwrap().parent.as_ref().cloned();
        let Some((goal, goal_rotation)) = self.goal() else { return; };
        let weight = self.weight.clamp(0.0, 1.0);

        // last frame's ik layers off first: the chain is solved on the clips' pose, not on its own result
        for node in [&root, &mid, end] { Self::drop_stale(node, frame); }

        let world = |node: &NodeItem| node.read().unwrap().get_full_transform();
        let (root_w, mid_w, end_w) = (world(&root), world(&mid), world(end));
        let above_w = above.as_ref().map(|node| world(node)).unwrap_or_else(Matrix4::identity);
        if ![&above_w, &root_w, &mid_w, &end_w].iter().all(|m| m.iter().all(|v| v.is_finite())) || !goal.iter().all(|v| v.is_finite()) { return; }

        // the animated locals (translation, scale) - read before any layer of this frame changes the chain
        let local = |parent: &Matrix4<f32>, child: &Matrix4<f32>| parent.try_inverse().map(|inverse| inverse * child);
        let (Some(root_l), Some(mid_l), Some(end_l)) = (local(&above_w, &root_w), local(&root_w, &mid_w), local(&mid_w, &end_w)) else { return; };

        let (a, b, c) = (extract_translation_from_transform(&root_w), extract_translation_from_transform(&mid_w), extract_translation_from_transform(&end_w));
        let goal = c.lerp(&goal, weight);
        let (upper, lower) = ((b - a).norm(), (c - b).norm());
        let slack = (upper + lower) * 1e-4;
        let (near, far) = ((upper - lower).abs() + slack, upper + lower - slack);
        if upper < 1e-5 || lower < 1e-5 || near >= far { return; }
        let Some(dir) = (goal - a).try_normalize(1e-6) else { return; };
        let reach = (goal - a).norm().clamp(near, far);

        // the bend: where the clips have the middle joint - turns to the pole as the upper joint lines up with the goal (its side says nothing there)
        let across = |v: Vector3<f32>| v - dir * dir.dot(&v);
        let pole = Node::find_root_node(end.clone()).map(|root| extract_rotation_quat_from_transform(&root.read().unwrap().get_full_transform()) * self.pole).unwrap_or(self.pole);
        let pole_side = [pole, Vector3::y(), Vector3::x()].iter().find_map(|v| across(*v).try_normalize(1e-4)).unwrap_or_else(Vector3::z);
        let bend = across(b - a) / upper; // as long as the sine of the angle between the upper joint and the goal
        let hold = (bend.norm() / 0.15).min(1.0);
        let hold = 1.0 - (1.0 - hold * hold * (3.0 - 2.0 * hold)) * weight; // weight 0: the clips' side alone, no jump while fading in
        let side = (bend.try_normalize(1e-6).unwrap_or_else(Vector3::zeros) * hold + pole_side * (1.0 - hold)).try_normalize(1e-4).unwrap_or(pole_side);

        let along = (upper * upper - lower * lower + reach * reach) / (2.0 * reach);
        let elbow = a + dir * along + side * (upper * upper - along * along).max(0.0).sqrt();
        let hand = a + dir * reach;

        let turn_upper = UnitQuaternion::rotation_between(&(b - a), &(elbow - a)).unwrap_or_else(UnitQuaternion::identity);
        let turn_lower = UnitQuaternion::rotation_between(&(turn_upper * (c - b)), &(hand - elbow)).unwrap_or_else(UnitQuaternion::identity);

        let rotation = |m: &Matrix4<f32>| extract_rotation_quat_from_transform(m);
        let (above_r, root_r, mid_r, end_r) = (rotation(&above_w), rotation(&root_w), rotation(&mid_w), rotation(&end_w));
        let root_new = turn_upper * root_r;
        let mid_new = turn_lower * root_new * root_r.inverse() * mid_r;
        let end_new = match self.end_rotation
        {
            IkEndRotation::Follow => None,
            IkEndRotation::Keep => Some(end_r),
            IkEndRotation::Target => Some(goal_rotation.map_or(end_r, |target| end_r.try_slerp(&target, weight, 1.0e-6).unwrap_or(if weight < 0.5 { end_r } else { target }))),
        };

        Self::set_local(&root, &root_l, above_r.inverse() * root_new, frame);
        Self::set_local(&mid, &mid_l, root_new.inverse() * mid_new, frame);
        if let Some(end_new) = end_new { Self::set_local(end, &end_l, mid_new.inverse() * end_new, frame); }
    }

    fn drop_stale(node: &NodeItem, frame: u64)
    {
        let Some(joint) = node.read().unwrap().find_component::<Joint>() else { return; };
        component_downcast_mut!(joint, Joint);
        joint.drop_stale_layers(frame);
    }

    // the joint's pose for this frame: the animated local with the new turn, as a layer over the clips' ones (the joint drops it if it is not renewed)
    fn set_local(node: &NodeItem, local: &Matrix4<f32>, rotation: UnitQuaternion<f32>, frame: u64)
    {
        let Some(joint) = node.read().unwrap().find_component::<Joint>() else { return; };
        let mut transformation = JointTransformationData::from_matrix(local);
        transformation.rotation_quat = Some(rotation);

        component_downcast_mut!(joint, Joint);
        joint.get_data_mut().get_mut().animation_transforms.push(JointLayeredTransformData { layer_type: AnimationLayerType::Override, transformation, weight: 1.0, frame: Some(frame) });
    }

    fn node_picker(ui: &mut egui::Ui, id: &str, label: &str, item: &mut OptionOrId<NodeItem>, choices: &[NodeItem])
    {
        ui.horizontal(|ui|
        {
            ui.label(label);
            if let Some(node) = item.as_ref().cloned()
            {
                ui.label(node.read().unwrap().name.clone());
                if ui.button(RichText::new("🗑").color(Color32::LIGHT_RED)).clicked() { *item = OptionOrId::None; }
            }
            else
            {
                let mut selection: usize = 0;
                egui::ComboBox::from_id_salt(ui.make_persistent_id(id)).selected_text("").width(200.0).show_ui(ui, |ui|
                {
                    ui.selectable_value(&mut selection, 0, "");
                    for (i, node) in choices.iter().enumerate() { ui.selectable_value(&mut selection, i + 1, node.read().unwrap().name.clone()); }
                });
                if selection > 0 { *item = OptionOrId::Some(choices[selection - 1].clone()); }
            }
        });
    }
}

#[typetag::serde]
impl Component for TwoBoneIk
{
    component_impl_default!();
    component_impl_no_update_instance!();

    fn run_after_deserialize(&mut self, context: &mut crate::state::scene::components::component::DeserializationContext)
    {
        for item in [&mut self.end_joint, &mut self.target]
        {
            if !item.is_ref() { continue; }
            let id = item.id().unwrap_or_default().to_string();
            match context.nodes.iter().find(|node| node.read().unwrap().uuid == id)
            {
                Some(node) => *item = OptionOrId::Some(node.clone()),
                None => { console_error!("Two Bone IK: node with id {} not found", id); *item = OptionOrId::None; }
            }
        }
    }

    fn instantiable() -> bool
    {
        true
    }

    fn duplicatable(&self) -> bool
    {
        false
    }

    fn set_enabled(&mut self, state: bool)
    {
        self.base.is_enabled = state;
    }

    fn cleanup_node(&mut self, node: NodeItem) -> bool
    {
        let id = node.read().unwrap().id;
        let mut changed = false;
        for item in [&mut self.end_joint, &mut self.target]
        {
            if item.as_ref().is_some_and(|n| n.read().unwrap().id == id) { *item = OptionOrId::None; changed = true; }
        }
        changed
    }

    fn duplicate(&self) -> Option<crate::state::scene::components::component::ComponentItem>
    {
        None
    }

    fn update(&mut self, _node: NodeItem, _io: &mut InputOutput, _physics: &crate::state::scene::physics::physics_world::PhysicsWorld, _time: u128, _frame_scale: f32, frame: u64)
    {
        if !self.base.is_enabled || self.weight <= 0.0 { return; }
        let Some(end) = self.end_joint.as_ref().cloned() else { return; };
        self.solve(&end, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, node: Option<NodeItem>)
    {
        let children = node.as_ref().map(|node| Scene::list_all_child_nodes(&node.read().unwrap().nodes)).unwrap_or_default();
        let joints: Vec<NodeItem> = children.iter().filter(|n| n.read().unwrap().find_component::<Joint>().is_some()).cloned().collect();
        Self::node_picker(ui, "end_joint", "End Joint: ", &mut self.end_joint, &joints);
        Self::node_picker(ui, "target", "Target: ", &mut self.target, &children);

        ui.horizontal(|ui|
        {
            ui.label(if self.target.is_some() { "Target Offset: " } else { "Target Position: " });
            ui.add(egui::DragValue::new(&mut self.target_position.x).speed(0.01).prefix("x: "));
            ui.add(egui::DragValue::new(&mut self.target_position.y).speed(0.01).prefix("y: "));
            ui.add(egui::DragValue::new(&mut self.target_position.z).speed(0.01).prefix("z: "));
        });
        ui.horizontal(|ui|
        {
            ui.label("Pole: ").on_hover_text("root node space - where the middle joint bends to when the upper joint is in line with the target");
            ui.add(egui::DragValue::new(&mut self.pole.x).speed(0.01).prefix("x: "));
            ui.add(egui::DragValue::new(&mut self.pole.y).speed(0.01).prefix("y: "));
            ui.add(egui::DragValue::new(&mut self.pole.z).speed(0.01).prefix("z: "));
        });
        ui.add(egui::Slider::new(&mut self.weight, 0.0..=1.0).text("Weight"));
        ui.horizontal(|ui|
        {
            ui.label("End Rotation: ");
            egui::ComboBox::from_id_salt(ui.make_persistent_id("end_rotation")).selected_text(format!("{:?}", self.end_rotation)).show_ui(ui, |ui|
            {
                ui.selectable_value(&mut self.end_rotation, IkEndRotation::Follow, "Follow").on_hover_text("turns along with the joint above");
                ui.selectable_value(&mut self.end_rotation, IkEndRotation::Keep, "Keep").on_hover_text("keeps the world turn of the clips");
                ui.selectable_value(&mut self.end_rotation, IkEndRotation::Target, "Target").on_hover_text("takes the target node's turn");
            });
        });
    }
}
