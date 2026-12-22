use super::*;
use std::cmp::Reverse;

impl<'a> Context<'a, '_> {
    pub(super) fn protected_host(
        &self,
        owner: &'a Class,
        flags: u16,
        qualifier: &Class,
    ) -> Result<Option<&'a Class>> {
        if self.classes.target_level < 11
            && flags & PRIVATE != 0
            && self.class.name != owner.name
            && self.classes.member_accessible(self.class, owner, flags)?
        {
            return Ok(Some(owner));
        }
        if flags & PROTECTED == 0
            || self.class.enclosing.is_none()
            || owner.name.rsplit_once('/').map(|p| p.0)
                == self.class.name.rsplit_once('/').map(|p| p.0)
        {
            return Ok(None);
        }
        Ok(self
            .classes
            .protected_scope(self.class, owner, flags, qualifier)?
            .filter(|scope| scope.name != self.class.name))
    }

    pub(super) fn field_reference(
        &mut self,
        owner: &'a Class,
        qualifier: &'a Class,
        field: &Field,
        offset: Option<usize>,
    ) -> Result<(FieldRef<'a>, &'a Class)> {
        if self.pool.emitting {
            if let Some(scope) = self.serial_access {
                scope.field(self.classes, owner, field, offset);
            }
            crate::lint::api::field(self.classes, self.class, owner, field, offset);
        }
        self.check_enum_reference(owner, field, offset)?;
        if let Some(host) = self.protected_host(owner, field.flags, qualifier)? {
            let target = if field.flags & (STATIC | PRIVATE) == STATIC {
                qualifier
            } else {
                host
            };
            return Ok((FieldRef::Bridged(host, &target.name, false, offset), host));
        }
        self.access(owner, field.flags, &field.name)?;
        if !self
            .classes
            .protected_receiver_accessible(self.class, owner, field.flags, qualifier)?
        {
            return Err(format!(
                "'{}.{}' is inaccessible through {}",
                owner.name, field.name, qualifier.name
            ));
        }
        Ok((
            FieldRef::Direct(
                self.pool
                    .field(&qualifier.name, &field.name, &field.ty.descriptor()),
            ),
            qualifier,
        ))
    }

    /// A read or write of `field`, by the access method called at `site` if there is one.
    pub(super) fn emit_field(
        &mut self,
        reference: FieldRef<'_>,
        field: &Field,
        write: bool,
        site: Option<usize>,
    ) {
        if matches!(reference, FieldRef::Bridged(..)) {
            self.source_line(site);
        }
        let instance = field.flags & STATIC == 0;
        let (opcode, index) = self.field_access_index(reference, field, write);
        let change = match (reference, write) {
            (FieldRef::Bridged(..), true) => 0,
            (_, true) => -field.ty.width(),
            (_, false) => field.ty.width(),
        };
        self.code
            .indexed(opcode, index, change - i32::from(instance));
    }

    pub(super) fn field_access_index(
        &mut self,
        reference: FieldRef<'_>,
        field: &Field,
        write: bool,
    ) -> (u8, u16) {
        let instance = field.flags & STATIC == 0;
        let opcode = match (instance, write) {
            (false, false) => 0xb2,
            (false, true) => 0xb3,
            (true, false) => 0xb4,
            (true, true) => 0xb5,
        };
        match reference {
            FieldRef::Direct(index) => (opcode, index),
            FieldRef::Bridged(host, target, qualified_super, site) => {
                // javac's access method returns the assigned value.
                let params = if write {
                    vec![field.ty.erased()]
                } else {
                    vec![]
                };
                (
                    0xb8,
                    self.protected_index(
                        host,
                        (target, &field.name),
                        field.ty.descriptor(),
                        opcode,
                        params,
                        field.ty.erased(),
                        (qualified_super, site),
                        Default::default(),
                    ),
                )
            }
        }
    }

    pub(super) fn protected_call_index(
        &mut self,
        method: &calls::Candidate<'_>,
        site: Option<usize>,
    ) -> u16 {
        let is_static = method.flags & STATIC != 0;
        // javac's `Lower.accessClass` puts a private method's access method in its owner, also
        // when reached through `C.super`.
        let host = if method.flags & PRIVATE != 0 {
            method.owner
        } else {
            method.access_from
        };
        self.protected_index(
            host,
            (&host.name, &method.name),
            method.descriptor(),
            if is_static {
                0xb8
            } else if method.flags & PRIVATE != 0 {
                0xb7
            } else {
                0xb6
            },
            method.declared_params(),
            method.ret.erased(),
            (false, site),
            method.exceptions.clone(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn protected_index(
        &mut self,
        host: &Class,
        member: (&str, &str),
        descriptor: String,
        opcode: u8,
        args: Vec<Type>,
        ret: Type,
        access: (bool, Option<usize>),
        thrown: Sparse<String>,
    ) -> u16 {
        let signature = (descriptor, args, ret, thrown);
        self.access_index(host, member, opcode, signature, access, None)
    }

    /// An access method that updates a field with `update`, for an instance field if `instance`.
    pub(super) fn update_access_index(
        &mut self,
        host: &Class,
        member: (&str, &str),
        field: &Field,
        access: (bool, Option<usize>),
        update: FieldUpdate,
    ) -> u16 {
        let instance = field.flags & STATIC == 0;
        let args = match &update {
            FieldUpdate::Assign { right, .. } => vec![right.clone()],
            FieldUpdate::Concat => vec![Type::Object("java/lang/Object".into())],
            FieldUpdate::Increment { .. } => vec![],
        };
        self.access_index(
            host,
            member,
            if instance { 0xb5 } else { 0xb3 },
            (
                field.ty.descriptor(),
                args,
                field.ty.erased(),
                Default::default(),
            ),
            access,
            Some(update),
        )
    }

    fn access_index(
        &mut self,
        host: &Class,
        (owner, name): (&str, &str),
        opcode: u8,
        (descriptor, args, ret, thrown): (String, Vec<Type>, Type, Sparse<String>),
        (qualified_super, site): (bool, Option<usize>),
        update: Option<FieldUpdate>,
    ) -> u16 {
        // A type probe must not number access methods before the code that uses them.
        if !self.pool.emitting {
            return self.pool.method(&host.name, "access$", &descriptor);
        }
        let field = matches!(opcode, 0xb2..=0xb5);
        let code = update.as_ref().map_or_else(
            || usize::from(matches!(opcode, 0xb3 | 0xb5)) * 2,
            FieldUpdate::access_code,
        ) + usize::from(qualified_super);
        // javac clones a symbol accessed through another class for each access, so only access
        // methods of the host's own members are shared.
        let own = owner == host.name
            && if field {
                host.fields
                    .iter()
                    .any(|f| f.name == name && f.ty.descriptor() == descriptor)
            } else {
                host.methods
                    .iter()
                    .any(|m| m.name == name && host.binary_descriptor(m) == descriptor)
            };
        // A known site stands for javac's clone at each access, which code compiled more than
        // once shares.
        let shared = match site {
            _ if own => String::new(),
            Some(site) => format!("{code}@{site}"),
            None => (code + 1).to_string(),
        };
        let number = self.access_number(
            host,
            format!("{}|{owner}.{name}:{descriptor}|{field}|{shared}", host.name),
        );
        let mut bridges = host.protected_calls.borrow_mut();
        let index = bridges
            .iter()
            .position(|b| b.order == (number, code) && b.name != "<init>")
            .unwrap_or_else(|| {
                let index = bridges.len();
                let mut params = vec![];
                if matches!(opcode, 0xb4..=0xb7) {
                    params.push(("receiver".into(), Type::Object(host.name.clone().into())));
                }
                params.extend(
                    args.into_iter()
                        .enumerate()
                        .map(|(i, ty)| (format!("arg{i}"), ty)),
                );
                let bridge = Method {
                    deprecated: false,
                    binary_metadata: None,
                    source_span: None,
                    name: format!("access${number}{}{}", code / 10, code % 10),
                    flags: STATIC
                        | 0x1000
                        | if host.flags & INTERFACE != 0 {
                            PUBLIC
                        } else {
                            0
                        },
                    params,
                    ret,
                    binary_signature: None,
                    final_params: Default::default(),
                    body: vec![].into(),
                    exceptions: thrown,
                    annotations: Default::default(),
                    parameter_annotations: Default::default(),
                    override_site: None,
                };
                bridges.push(ProtectedCall {
                    used: true,
                    order: (number, code),
                    owner: owner.into(),
                    name: name.into(),
                    descriptor,
                    opcode,
                    bridge,
                    update,
                    sequence: next_sequence(self.classes),
                });
                index
            });
        if self.classes.target_level < 11 {
            let earlier = self
                .classes
                .sequence_paths
                .borrow()
                .get(bridges[index].sequence)
                .is_some_and(|p| {
                    access_path(self.classes, self.classes.access_sequence.get()) < *p
                });
            if earlier {
                bridges[index].sequence = next_sequence(self.classes);
            }
        }
        let bridge = &bridges[index].bridge;
        self.pool.access_method(
            &host.name,
            &bridge.name,
            &bridge.descriptor(),
            host.flags & INTERFACE != 0,
        )
    }
}

/// javac's `Lower.accessed`: the number of the accessed symbol within the top-level class.
fn access_number(classes: &Classes<'_>, host: &Class, key: String) -> usize {
    let mut top = host;
    while let Some(outer) = top.enclosing.as_deref()
        && let Ok(class) = classes.get(outer)
    {
        top = class;
    }
    let mut numbers = classes.access_numbers.borrow_mut();
    let accessed = numbers.entry(top.name.clone()).or_default();
    let number = accessed.iter().position(|k| *k == key).unwrap_or_else(|| {
        accessed.push(key);
        accessed.len() - 1
    });
    // The access that `Lower` reaches first.
    let place = access_path(classes, next_sequence(classes));
    let mut positions = classes.access_positions.borrow_mut();
    let positions = positions.entry(top.name.clone()).or_default();
    if number == positions.len() {
        positions.push(place);
    } else if place < positions[number] {
        positions[number] = place;
    }
    number
}

pub(super) fn top_level<'c>(classes: &'c Classes<'_>, class: &'c Class) -> &'c Class {
    let mut top = class;
    while let Some(outer) = top.enclosing.as_deref()
        && let Ok(class) = classes.get(outer)
    {
        top = class;
    }
    top
}

/// The source-order path of a class within its top-level or local class group.
fn lower_class_path(classes: &Classes<'_>, class: &Class) -> Option<Vec<LowerStep>> {
    let mut path = vec![];
    let mut current = class;
    loop {
        if current.local.is_some() || current.anonymous.is_some() {
            path.extend(classes.local_lower_path.borrow().iter().rev().copied());
            break;
        }
        let Some(outer) = current.enclosing.as_deref() else {
            break;
        };
        path.push(LowerStep::Position(
            current.hierarchy_sites.as_ref()?.declaration,
        ));
        current = classes.get(outer).ok()?;
    }
    path.reverse();
    Some(path)
}

// Local and anonymous classes are emitted while compiling a method.
// Give their members a common position between surrounding accesses
// so a field initializer can precede an earlier-emitted getter.
pub(super) fn enter_local_group<'c>(classes: &'c Classes<'_>) -> LowerScope<'c> {
    let slot = &classes.local_lower_path;
    let previous = (classes.target_level < 11)
        .then(|| slot.replace(access_path(classes, next_sequence(classes))));
    LowerScope(slot, previous)
}

// Lower visits the arguments before the receiver. Local classes in
// the receiver have their own compilation contexts, so the receiver's
// deferred access frame alone does not order their access methods.
pub(super) fn call_position<'c>(classes: &'c Classes<'_>, order: LowerStep) -> CallPosition<'c> {
    let path = &classes.lower_path;
    path.borrow_mut().push(order);
    CallPosition(path)
}

pub(super) struct CallPosition<'c>(&'c std::cell::RefCell<Vec<LowerStep>>);

impl Drop for CallPosition<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().pop();
    }
}

fn access_path(classes: &Classes<'_>, sequence: usize) -> Vec<LowerStep> {
    let path = classes.lower_path.borrow();
    let mut position = Vec::with_capacity(path.len() + 1);
    position.extend_from_slice(&path);
    position.push(LowerStep::Position(sequence));
    position
}

/// Sets where `Lower` translates a member of `class` at `offset` until the scope ends.
pub(super) fn enter_lower_member<'c, 'a>(
    classes: &'c Classes<'a>,
    class: &Class,
    offset: usize,
) -> LowerScope<'c> {
    let previous = (classes.target_level < 11)
        .then(|| lower_class_path(classes, class))
        .flatten()
        .map(|mut path| {
            path.push(LowerStep::Position(offset));
            classes.lower_path.replace(path)
        });
    LowerScope(&classes.lower_path, previous)
}

pub(super) struct LowerScope<'c>(
    &'c std::cell::RefCell<Vec<LowerStep>>,
    Option<Vec<LowerStep>>,
);

impl Drop for LowerScope<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.1.take() {
            self.0.replace(previous);
        }
    }
}

// LambdaToMethod prepends each lambda after visiting its body. A
// nested lambda therefore follows its parent, with siblings in reverse
// order. Use the member offset first since constructors can emit field
// initializers out of source order.
pub(super) fn enter_lambda<'c>(classes: &'c Classes<'_>, class: &Class) -> LowerScope<'c> {
    if classes.compiler_level >= 24 || classes.target_level >= 11 {
        return LowerScope(&classes.lower_path, None);
    }
    let previous = lower_class_path(classes, class).map(|mut path| {
        if let Some(suffix) = classes.lower_path.borrow().strip_prefix(&path[..]) {
            if let Some(&LowerStep::Position(member)) = suffix.first() {
                path.push(LowerStep::Lambda(Reverse(member)));
            } else {
                path.extend(
                    suffix
                        .iter()
                        .take_while(|s| matches!(s, LowerStep::Lambda(_))),
                );
            }
        }
        path.push(LowerStep::Lambda(Reverse(next_sequence(classes))));
        classes.lower_path.replace(path)
    });
    LowerScope(&classes.lower_path, previous)
}

/// Before nestmates javac numbers access methods as `Lower` translates the top-level class, outer
/// members in source order around nested classes. ravac compiles nested classes first, so rename
/// the access methods of a class's nest in that order once all are compiled.
pub(crate) fn renumber_accesses(class: &Class, classes: &Classes<'_>, pool: &mut Pool) {
    if classes.target_level >= 11 {
        return;
    }
    let top = top_level(classes, class).name.clone();
    let mut renumbering = classes.access_renumbering.borrow_mut();
    let numbers = renumbering.entry(top.clone()).or_insert_with(|| {
        let positions = classes.access_positions.borrow();
        let positions = positions.get(&top).map_or(&[][..], Vec::as_slice);
        let mut order: Vec<usize> = (0..positions.len()).collect();
        order.sort_by(|&a, &b| positions[a].cmp(&positions[b]));
        let mut numbers = vec![0; order.len()];
        for (new, old) in order.into_iter().enumerate() {
            numbers[old] = new;
        }
        numbers
    });
    let mut renames = HashMap::default();
    for (old, &new) in numbers.iter().enumerate() {
        if old != new {
            for code in 0..100 {
                renames.insert(
                    format!("access${old}{code:02}"),
                    format!("access${new}{code:02}"),
                );
            }
        }
    }
    if !renames.is_empty() {
        pool.rename_accessors(&renames);
    }
    let mut bridges = class.protected_calls.borrow_mut();
    for bridge in bridges.iter_mut() {
        if let Some(&new) = numbers.get(bridge.order.0) {
            bridge.order.0 = new;
            if let Some(name) = renames.get(&bridge.bridge.name) {
                bridge.bridge.name = name.clone();
            }
        }
    }
    // Access methods follow the class's members in the order `Lower` creates them.
    let paths = classes.sequence_paths.borrow();
    let path = |sequence: usize| paths.get(sequence).map_or(&[][..], Vec::as_slice);
    bridges.sort_by(|a, b| (path(a.sequence), a.sequence).cmp(&(path(b.sequence), b.sequence)));
    let mut sequences: Vec<usize> = bridges.iter().map(|b| b.sequence).collect();
    sequences.sort_unstable();
    for (bridge, sequence) in bridges.iter_mut().zip(sequences) {
        bridge.sequence = sequence;
    }
}

pub(super) fn constructor_bridge(
    caller: &Class,
    owner: &Class,
    target: &Method,
    classes: &Classes<'_>,
) -> Result<Option<(String, usize)>> {
    if classes.target_level >= 11 || target.flags & PRIVATE == 0 || caller.name == owner.name {
        return Ok(None);
    }
    let descriptor = owner.binary_descriptor(target);
    // javac's `Lower.needsPrivateAccess` makes a private constructor of a local class
    // package-private instead.
    if locally_nested(owner, classes)? {
        classes
            .relaxed_constructors
            .borrow_mut()
            .insert((owner.name.clone(), descriptor));
        return Ok(None);
    }
    let mut bridges = owner.protected_calls.borrow_mut();
    if let Some(index) = bridges
        .iter()
        .position(|b| b.name == "<init>" && b.descriptor == descriptor)
    {
        access_number(classes, owner, format!("{}|<init>{descriptor}", owner.name));
        return Ok(Some((
            owner.binary_descriptor(&bridges[index].bridge),
            index,
        )));
    }
    let mut params: Vec<_> = target
        .params
        .iter()
        .map(|(n, t)| (n.clone(), t.erased()))
        .collect();
    let mut marker =
        Type::Object(crate::classfile::synthetic::constructor_tag(owner, classes)?.into());
    while owner.methods.iter().any(|m| {
        m.name == "<init>"
            && m.params.len() == params.len() + 1
            && m.params[..params.len()]
                .iter()
                .zip(&params)
                .all(|((_, a), (_, b))| a.erased() == *b)
            && m.params.last().unwrap().1.erased() == marker
    }) {
        marker = marker.array_of(1);
    }
    params.extend(
        owner
            .local_captures()
            .map(|c| (c.field.name.clone(), c.field.ty.erased())),
    );
    params.push(("<access>".into(), marker));
    let outer = usize::from(owner.outer_instance().is_some());
    for (i, (name, _)) in params.iter_mut().enumerate() {
        *name = format!("x{}", i + outer);
    }
    let bridge = Method {
        name: "<init>".into(),
        params,
        ret: Type::Void,
        flags: 0x1000,
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        binary_signature: None,
        final_params: Default::default(),
        body: vec![].into(),
        exceptions: target.exceptions.clone(),
        annotations: Default::default(),
        parameter_annotations: Default::default(),
        override_site: None,
    };
    let result = (owner.binary_descriptor(&bridge), bridges.len());
    let number = access_number(classes, owner, format!("{}|<init>{descriptor}", owner.name));
    bridges.push(ProtectedCall {
        used: false,
        order: (number, 0),
        owner: owner.name.clone(),
        name: bridge.name.clone(),
        descriptor,
        opcode: 0xb7,
        bridge,
        update: None,
        sequence: next_sequence(classes),
    });
    Ok(Some(result))
}

/// Access methods first used in a call's receiver: javac's `Lower.visitApply` translates the
/// arguments before the receiver, so these get their numbers after the arguments'.
#[derive(Default)]
pub(super) struct AccessFrame {
    /// The key, host and placeholder number of each access method.
    entries: Vec<(String, String, usize)>,
    /// Whether the receiver is done, so that the arguments number their own.
    paused: bool,
}

const PLACEHOLDER: usize = 1 << 30;

impl<'a> Context<'a, '_> {
    /// Evaluates a call's receiver, holding back the numbers of its access methods.
    pub(super) fn receiver_qualifier(
        &mut self,
        expr: &Expr,
        selector: Option<usize>,
    ) -> Result<Qualifier<'a, Type>> {
        // Pre-nestmate targets renumber all accessors by path.
        let defer = self.pool.emitting && self.classes.target_level >= 11;
        if defer {
            self.access_frames.push(AccessFrame::default());
        }
        let _position = (self.pool.emitting && self.classes.target_level < 11)
            .then(|| call_position(self.classes, LowerStep::Receiver));
        let qualifier = self.materialized_qualifier(expr, CallContext::standalone(expr), selector);
        if defer && let Some(frame) = self.access_frames.last_mut() {
            frame.paused = true;
        }
        qualifier
    }

    fn access_number(&mut self, host: &Class, key: String) -> usize {
        let Some(depth) = self.access_frames.iter().rposition(|f| !f.paused) else {
            return access_number(self.classes, host, key);
        };
        if known_access_number(self.classes, host, &key).is_some() {
            return access_number(self.classes, host, key);
        }
        for frame in &self.access_frames {
            if let Some((.., number)) = frame.entries.iter().find(|(k, ..)| *k == key) {
                return *number;
            }
        }
        let number = PLACEHOLDER + self.classes.access_placeholders.get();
        self.classes
            .access_placeholders
            .set(number - PLACEHOLDER + 1);
        self.access_frames[depth]
            .entries
            .push((key, host.name.clone(), number));
        number
    }

    /// Ends the innermost receiver frame: its access methods join the enclosing receiver's, or
    /// get their numbers.
    #[inline(never)]
    pub(super) fn number_receiver_accesses(&mut self) {
        let Some(frame) = self.access_frames.pop() else {
            return;
        };
        if let Some(outer) = self.access_frames.iter_mut().rev().find(|f| !f.paused) {
            outer.entries.extend(frame.entries);
            return;
        }
        number_accesses(self.classes, self.pool, frame.entries);
    }

    /// Holds back the numbers of access methods in a lambda body: javac 21 appends lambda
    /// methods to the class, so `Lower` reaches them last.
    pub(super) fn defer_lambda_accesses(&mut self) {
        if self.classes.compiler_level < 24 && self.classes.target_level >= 11 && self.pool.emitting
        {
            self.access_frames.push(AccessFrame::default());
        }
    }

    /// Ends the frame [`Self::defer_lambda_accesses`] pushed above `depth` frames.
    pub(super) fn finish_lambda_accesses(&mut self, depth: usize) {
        if self.classes.compiler_level < 24 && self.classes.target_level >= 11 && self.pool.emitting
        {
            while self.access_frames.len() > depth + 1 {
                self.number_receiver_accesses();
            }
            if let Some(frame) = self.access_frames.pop() {
                let mut lambdas = self.classes.lambda_accesses.borrow_mut();
                lambdas
                    .entry(self.class.name.clone())
                    .or_default()
                    .push(frame.entries);
            }
        }
    }
}

/// Numbers the access methods of the class's lambda bodies in javac 21's order: it prepends
/// each lambda method once its body is translated.
pub(super) fn number_lambda_accesses(class: &Class, classes: &Classes<'_>, pool: &mut Pool) {
    let lambdas = classes.lambda_accesses.borrow_mut().remove(&class.name);
    for entries in lambdas.into_iter().flatten().rev() {
        number_accesses(classes, pool, entries);
    }
}

fn number_accesses(classes: &Classes<'_>, pool: &mut Pool, entries: Vec<(String, String, usize)>) {
    let mut renames = HashMap::default();
    for (key, host, placeholder) in entries {
        let Ok(host) = classes.get(&host) else {
            continue;
        };
        let number = access_number(classes, host, key);
        let mut bridges = host.protected_calls.borrow_mut();
        let taken: Vec<usize> = bridges
            .iter()
            .filter(|b| b.order.0 == number)
            .map(|b| b.order.1)
            .collect();
        for bridge in bridges.iter_mut().filter(|b| b.order.0 == placeholder) {
            let code = bridge.order.1;
            let name = format!("access${number}{}{}", code / 10, code % 10);
            renames.insert(bridge.bridge.name.clone(), name.clone());
            bridge.bridge.name = name;
            bridge.order.0 = number;
            bridge.sequence = next_sequence(classes);
            if taken.contains(&code) {
                bridge.used = false;
            }
        }
    }
    if !renames.is_empty() {
        pool.rename_accessors(&renames);
    }
}

/// Whether `class` is a local or anonymous class, or nested in one.
fn locally_nested(class: &Class, classes: &Classes<'_>) -> Result<bool> {
    let mut current = class;
    loop {
        if current.local.is_some() || current.anonymous.is_some() {
            return Ok(true);
        }
        let Some(outer) = current.enclosing.as_deref() else {
            return Ok(false);
        };
        current = classes.get(outer)?;
    }
}

fn next_sequence(classes: &Classes<'_>) -> usize {
    let sequence = classes.access_sequence.get();
    classes.access_sequence.set(sequence + 1);
    if classes.target_level < 11 {
        let mut paths = classes.sequence_paths.borrow_mut();
        paths.resize(sequence, vec![]);
        paths.push(access_path(classes, sequence));
    }
    sequence
}

fn known_access_number(classes: &Classes<'_>, host: &Class, key: &str) -> Option<usize> {
    let mut top = host;
    while let Some(outer) = top.enclosing.as_deref()
        && let Ok(class) = classes.get(outer)
    {
        top = class;
    }
    let numbers = classes.access_numbers.borrow();
    numbers.get(&top.name)?.iter().position(|k| k == key)
}

pub(super) fn emit(class: &Class, classes: &Classes<'_>, pool: &mut Pool) -> Result<()> {
    let mut calls = class.protected_calls.take();
    calls.sort_by_key(|b| b.sequence);
    for call in calls.into_iter().filter(|b| b.used) {
        let mut ctx = Context::new(class, classes, &call.bridge, pool);
        ctx.source_line(class.hierarchy_sites.as_ref().map(|s| s.declaration));
        if let Some(update) = &call.update {
            ctx.update_access_body(&call, update)?;
            let code = ctx.code;
            pool.add_access_method(call.bridge, code);
            continue;
        }
        let mut slot = 0;
        let mut params = call.bridge.params.as_slice();
        if call.name == "<init>" {
            ctx.code.local(0x19, slot, 1)?;
            slot += 1;
            if class.outer_instance().is_some() {
                ctx.code.local(0x19, slot, 1)?;
                slot += 1;
            }
            ctx.code.max_locals = slot + call.bridge.parameter_slots() as usize;
            params = &params[..params.len() - 1];
        }
        for (_, ty) in params {
            ctx.code.load(slot, ty)?;
            slot += ty.width() as usize;
        }
        if matches!(call.opcode, 0xb3 | 0xb5) {
            let width = call.bridge.ret.width();
            let op = match (call.opcode == 0xb5, width) {
                (true, 1) => 0x5a,
                (true, _) => 0x5d,
                (false, 1) => 0x59,
                (false, _) => 0x5c,
            };
            ctx.code.op(op, width);
        }
        let index = if matches!(call.opcode, 0xb2..=0xb5) {
            ctx.pool.field(&call.owner, &call.name, &call.descriptor)
        } else if classes.get(&call.owner)?.flags & INTERFACE != 0 {
            ctx.pool
                .interface_method(&call.owner, &call.name, &call.descriptor)
        } else {
            ctx.pool.method(&call.owner, &call.name, &call.descriptor)
        };
        let produced = if matches!(call.opcode, 0xb3 | 0xb5) {
            0
        } else {
            call.bridge.ret.width()
        };
        ctx.code.indexed(call.opcode, index, produced - slot as i32);
        ctx.emit_return_at(None)?;
        let code = ctx.code;
        pool.add_access_method(call.bridge, code);
    }
    Ok(())
}

impl Context<'_, '_> {
    /// javac's `accessDef` body `return ref op= arg` or `return ref++`, as Gen compiles it.
    fn update_access_body(&mut self, call: &ProtectedCall, update: &FieldUpdate) -> Result<()> {
        let instance = call.opcode == 0xb5;
        let field = call.bridge.ret.clone();
        let width = field.width();
        let index = self.pool.field(&call.owner, &call.name, &call.descriptor);
        let inline = matches!(update, FieldUpdate::Concat)
            && self.classes.concat_mode == strings::ConcatMode::Inline;
        if inline {
            self.start_builder();
        }
        if instance {
            self.code.load(0, &call.bridge.params[0].1)?;
            self.code.op(if inline { 0x5a } else { 0x59 }, 1);
        }
        self.code.indexed(
            if instance { 0xb4 } else { 0xb2 },
            index,
            width - i32::from(instance),
        );
        let stash = |ctx: &mut Self| {
            let op = match (instance, width) {
                (true, 1) => 0x5a,
                (true, _) => 0x5d,
                (false, 1) => 0x59,
                (false, _) => 0x5c,
            };
            ctx.code.op(op, width);
        };
        match update {
            FieldUpdate::Increment { opcode, post } => {
                if *post {
                    stash(self);
                }
                match field {
                    Type::Long => self.code.long(1, self.pool),
                    Type::Float => self.code.float(1., self.pool),
                    Type::Double => self.code.double(1., self.pool),
                    _ => self.code.integer(1, self.pool),
                }
                self.arithmetic(&field, &field, *opcode)?;
                self.narrow_integer(&field);
                if !*post {
                    stash(self);
                }
            }
            FieldUpdate::Assign {
                opcode,
                left,
                right,
            } => {
                self.convert_numeric(&field, left);
                self.code.load(usize::from(instance), right)?;
                let shift = (0x78..=0x7d).contains(opcode);
                if shift && *right == Type::Long {
                    self.code.op(0x88, -1);
                }
                // A shift pops its `int` distance, not a second operand of the left type.
                self.code
                    .op(*opcode, if shift { -1 } else { -left.width() });
                if field == Type::Boolean {
                    // The access method finds the `int` operator, coerced to `boolean` like `byte`.
                    self.code.op(0x91, 0);
                } else if field != *left {
                    self.convert_numeric(left, &field);
                    self.narrow_integer(&field);
                }
                stash(self);
            }
            FieldUpdate::Concat if inline => {
                let object = Type::Object("java/lang/Object".into());
                self.append_string(&field)?;
                self.code.load(usize::from(instance), &object)?;
                self.append_string(&object)?;
                self.builder_string();
                stash(self);
            }
            FieldUpdate::Concat => {
                self.code.load(
                    usize::from(instance),
                    &Type::Object("java/lang/Object".into()),
                )?;
                let string = Type::Object("java/lang/String".into());
                self.concat_strings(&[string.clone(), string])?;
                stash(self);
            }
        }
        self.code.indexed(
            if instance { 0xb5 } else { 0xb3 },
            index,
            -width - i32::from(instance),
        );
        self.emit_return_at(None)
    }
}
