use nalgebra::{Rotation3, Unit, Vector3};
use rapier3d::prelude::{Pose, Rotation, SharedShape, Vector};
use serde::{Deserialize, Serialize};

// A frame joint (forestry machines, wheel loaders): the vehicle bends in the middle instead of turning its wheels, the steering's max angle is the whole bend.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct VehicleArticulationSettings
{
    pub enabled: bool,
    pub pivot: Vector3<f32>, // chassis space
    pub front_node: String, // the part ahead of the joint, turned around it - empty = none
    pub front_uuid: String,
    pub rear_node: String, // the part behind it
    pub rear_uuid: String,
    pub front_share: f32, // of the bend, the rest turns the rear the other way
    pub rate: f32, // degrees/s the bend changes at most
}

impl Default for VehicleArticulationSettings
{
    fn default() -> Self
    {
        Self
        {
            enabled: false,
            pivot: Vector3::zeros(),
            front_node: String::new(),
            front_uuid: String::new(),
            rear_node: String::new(),
            rear_uuid: String::new(),
            front_share: 0.5,
            rate: 50.0,
        }
    }
}

impl VehicleArticulationSettings
{
    // the turn of the front and of the rear part (rad, positive = left) at a whole bend
    pub fn turns(&self, bend: f32) -> (f32, f32)
    {
        let share = self.front_share.clamp(0.0, 1.0);

        (bend * share, -bend * (1.0 - share))
    }

    pub fn ahead(&self, point: &Vector3<f32>, forward: &Vector3<f32>) -> bool
    {
        (point - self.pivot).dot(forward) > 0.0
    }

    // a chassis point of a part turned around the joint
    pub fn turned(&self, point: &Vector3<f32>, up: &Vector3<f32>, turn: f32) -> Vector3<f32>
    {
        self.pivot + Rotation3::from_axis_angle(&Unit::new_normalize(*up), turn) * (point - self.pivot)
    }

    fn pose(&self, up: &Vector3<f32>, turn: f32) -> Pose
    {
        let rotation = Rotation3::from_axis_angle(&Unit::new_normalize(*up), turn);
        let moved = self.pivot - rotation * self.pivot;
        let q = nalgebra::UnitQuaternion::from_rotation_matrix(&rotation);

        Pose::from_parts(Vector::new(moved.x, moved.y, moved.z), Rotation::from_xyzw(q.i, q.j, q.k, q.w))
    }
}

// the collision body in the rest pose: the hulls of the front part, of the rear part and of what belongs to neither
#[derive(Clone, Default)]
pub struct ArticulatedShape
{
    pub front: Vec<SharedShape>,
    pub rear: Vec<SharedShape>,
    pub fixed: Vec<SharedShape>,
}

impl ArticulatedShape
{
    pub fn bent(&self, settings: &VehicleArticulationSettings, up: &Vector3<f32>, bend: f32) -> Option<SharedShape>
    {
        let (front, rear) = settings.turns(bend);
        let placed = |shapes: &[SharedShape], pose: Pose| shapes.iter().map(move |shape| (pose, shape.clone())).collect::<Vec<_>>();

        let mut parts = placed(&self.front, settings.pose(up, front));
        parts.extend(placed(&self.rear, settings.pose(up, rear)));
        parts.extend(placed(&self.fixed, Pose::IDENTITY));

        (!parts.is_empty()).then(|| SharedShape::compound(parts))
    }
}
