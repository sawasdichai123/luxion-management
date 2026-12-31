use crate::domain::Plan;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path};

pub fn parse(output: &str) -> Result<Plan, String> {
    let plan =
        serde_json::from_str(output).map_err(|error| format!("อ่านแผน JSON ไม่ได้ ({error})"))?;
    validate(&plan)?;
    Ok(plan)
}

pub fn validate(plan: &Plan) -> Result<(), String> {
    if plan.tasks.is_empty() {
        return Err("แผนต้องมีอย่างน้อยหนึ่งงาน".into());
    }

    let mut indegrees = HashMap::new();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for task in &plan.tasks {
        if task.id.trim().is_empty()
            || task.title.trim().is_empty()
            || task.done_when.trim().is_empty()
        {
            return Err("ทุกงานต้องมีรหัส ชื่อ และเกณฑ์เสร็จ".into());
        }
        if task.scope.is_empty() || task.scope.iter().any(|entry| !valid_scope(entry)) {
            return Err(format!("ขอบเขตไฟล์ของงาน {} ต้องอยู่ในโปรเจกต์", task.id));
        }
        let dependencies: HashSet<_> = task.depends_on.iter().collect();
        if dependencies.len() != task.depends_on.len() {
            return Err(format!("งาน {} อ้างงานก่อนหน้าซ้ำ", task.id));
        }
        if indegrees
            .insert(task.id.as_str(), dependencies.len())
            .is_some()
        {
            return Err(format!("รหัสงาน {} ซ้ำ", task.id));
        }
        for dependency in dependencies {
            dependents
                .entry(dependency.as_str())
                .or_default()
                .push(&task.id);
        }
    }

    if dependents
        .keys()
        .any(|dependency| !indegrees.contains_key(dependency))
    {
        return Err("แผนอ้างถึงงานก่อนหน้าที่ไม่มีอยู่".into());
    }
    let mut ready: VecDeque<_> = indegrees
        .iter()
        .filter_map(|(&task, &count)| (count == 0).then_some(task))
        .collect();
    let mut visited = 0;
    while let Some(task) = ready.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(task) {
            for child in children {
                let count = indegrees.get_mut(child).expect("validated task");
                *count -= 1;
                if *count == 0 {
                    ready.push_back(child);
                }
            }
        }
    }
    if visited != plan.tasks.len() {
        return Err("ลำดับงานในแผนมีการอ้างอิงวนกลับ".into());
    }
    Ok(())
}

fn valid_scope(entry: &str) -> bool {
    let portable = entry.replace('\\', "/");
    !portable.trim().is_empty()
        && !portable.contains([':', '\0'])
        && !portable
            .split('/')
            .any(|part| part.trim_end_matches(' ') == "..")
        && Path::new(&portable)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}
