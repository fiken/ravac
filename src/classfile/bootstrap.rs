use super::*;
use std::sync::Arc;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) struct LambdaMember(Arc<Member>);

#[derive(Hash, PartialEq, Eq)]
struct Member {
    owner: String,
    name: String,
    descriptor: String,
    interface: bool,
}

impl LambdaMember {
    pub fn new(owner: &str, name: &str, descriptor: String, interface: bool) -> Self {
        Self(Arc::new(Member {
            owner: owner.into(),
            name: name.into(),
            descriptor,
            interface,
        }))
    }

    pub fn parts(&self) -> (String, String, String) {
        let m = &self.0;
        (m.owner.clone(), m.name.clone(), m.descriptor.clone())
    }

    fn index(&self, pool: &mut ConstantPool) -> u16 {
        let m = &self.0;
        if m.interface {
            pool.interface_method(&m.owner, &m.name, &m.descriptor)
        } else {
            pool.method(&m.owner, &m.name, &m.descriptor)
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
pub(super) enum Bootstrap {
    Indexed(u16, Vec<u16>),
    Lambda {
        sam: String,
        implementation: (u8, LambdaMember),
        instantiated: String,
        alternate: Option<AlternateFactory>,
    },
    /// A `StringConcatFactory` call, with the recipe and its constants for
    /// `makeConcatWithConstants`.
    Concat(Option<(String, Vec<String>)>),
}

/// The bootstrap method handles that javac enters after all the arguments.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Factory {
    Lambda { alternate: bool },
    Concat { constants: bool },
}

impl Bootstrap {
    /// The bootstrap with its lambda implementation method renamed per `renames`.
    pub(super) fn renamed(self, renames: &HashMap<LambdaMember, String>) -> Self {
        match self {
            Self::Lambda {
                sam,
                implementation: (kind, member),
                instantiated,
                alternate,
            } => {
                let member = match renames.get(&member) {
                    Some(name) => LambdaMember::new(
                        &member.0.owner,
                        name,
                        member.0.descriptor.clone(),
                        member.0.interface,
                    ),
                    None => member,
                };
                Self::Lambda {
                    sam,
                    implementation: (kind, member),
                    instantiated,
                    alternate,
                }
            }
            indexed => indexed,
        }
    }
}

impl From<(u16, Vec<u16>)> for Bootstrap {
    fn from((handle, arguments): (u16, Vec<u16>)) -> Self {
        Self::Indexed(handle, arguments)
    }
}

impl ConstantPool {
    pub fn lambda_member(&self, index: u16) -> Option<LambdaMember> {
        let item = |i: u16| self.items.get(usize::from(i).checked_sub(1)?);
        let utf = |i: u16| match item(i)? {
            Constant::Utf8(s) | Constant::AccessName(s) => Some(s.to_string()),
            _ => None,
        };
        let (class, nt, interface) = match item(index)? {
            Constant::Method(class, nt) => (class, nt, false),
            Constant::InterfaceMethod(class, nt) => (class, nt, true),
            _ => return None,
        };
        let Constant::Class(class) = item(*class)? else {
            return None;
        };
        let Constant::NameType(name, descriptor) = item(*nt)? else {
            return None;
        };
        Some(LambdaMember(Arc::new(Member {
            owner: utf(*class)?,
            name: utf(*name)?,
            descriptor: utf(*descriptor)?,
            interface,
        })))
    }

    pub fn lambda_factory(
        &mut self,
        name: &str,
        factory: &str,
        sam: &str,
        implementation: (u8, LambdaMember),
        instantiated: &str,
        alternate: Option<&AlternateFactory>,
    ) -> Result<u16> {
        self.dynamic(
            name,
            factory,
            Bootstrap::Lambda {
                sam: sam.into(),
                implementation,
                instantiated: instantiated.into(),
                alternate: alternate.cloned(),
            },
            Constant::InvokeDynamic,
        )
    }

    fn factory_handle(&mut self, factory: Factory) -> u16 {
        let alternate = match factory {
            Factory::Lambda { alternate } => alternate,
            Factory::Concat { constants } => {
                let (name, descriptor) = if constants {
                    ("makeConcatWithConstants", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;")
                } else {
                    ("makeConcat", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;")
                };
                let method = self.method("java/lang/invoke/StringConcatFactory", name, descriptor);
                return self.add(Constant::Handle(6, method));
            }
        };
        let meta = if alternate {
            self.method("java/lang/invoke/LambdaMetafactory", "altMetafactory", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;")
        } else {
            self.method("java/lang/invoke/LambdaMetafactory", "metafactory", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;")
        };
        self.add(Constant::Handle(6, meta))
    }

    fn lambda_arguments(
        &mut self,
        sam: &str,
        implementation: (u8, LambdaMember),
        instantiated: &str,
        alternate: Option<&AlternateFactory>,
    ) -> Vec<u16> {
        let sam = self.method_type(sam);
        let member = implementation.1.index(self);
        let mut args = vec![
            sam,
            self.add(Constant::Handle(implementation.0, member)),
            self.method_type(instantiated),
        ];
        if let Some(alternate) = alternate {
            // javac's bridge set always includes the method itself, so it always sets FLAG_BRIDGES.
            let flags = i32::from(alternate.serializable)
                | if alternate.markers.is_empty() { 0 } else { 2 }
                | 4;
            args.push(self.int(flags));
            if !alternate.markers.is_empty() {
                args.push(self.int(alternate.markers.len() as i32));
                for marker in &alternate.markers {
                    args.push(self.class(marker));
                }
            }
            args.push(self.int(alternate.bridges.len() as i32));
            for bridge in &alternate.bridges {
                args.push(self.method_type(bridge));
            }
        }
        args
    }

    pub(super) fn write_bootstraps(&mut self) -> Result<Vec<u8>> {
        let mut data = vec![];
        if self.bootstraps.is_empty() {
            return Ok(data);
        }
        let name = self.utf("BootstrapMethods");
        let mut table = vec![];
        let mut pending = Vec::new();
        count(&mut table, self.bootstraps.len())?;
        self.bootstrap_phase = true;
        for bootstrap in std::mem::take(&mut self.bootstraps) {
            let (method, args) = match bootstrap {
                Bootstrap::Indexed(method, args) => (method, args),
                Bootstrap::Concat(recipe) => {
                    pending.push((table.len(), Factory::Concat {
                        constants: recipe.is_some(),
                    }));
                    let args = recipe.map_or_else(Vec::new, |(recipe, constants)| {
                        std::iter::once(&recipe)
                            .chain(&constants)
                            .map(|text| self.string(text))
                            .collect()
                    });
                    (0, args)
                }
                Bootstrap::Lambda {
                    sam,
                    implementation,
                    instantiated,
                    alternate,
                } => {
                    pending.push((table.len(), Factory::Lambda {
                        alternate: alternate.is_some(),
                    }));
                    (
                        0,
                        self.lambda_arguments(
                            &sam,
                            implementation,
                            &instantiated,
                            alternate.as_ref(),
                        ),
                    )
                }
            };
            u2(&mut table, method);
            count(&mut table, args.len())?;
            for value in args {
                u2(&mut table, value);
            }
        }
        // javac assigns all bootstrap arguments before the factory handles.
        let mut handles = HashMap::default();
        for (offset, factory) in pending {
            let handle = *handles
                .entry(factory)
                .or_insert_with(|| self.factory_handle(factory));
            table[offset..offset + 2].copy_from_slice(&handle.to_be_bytes());
        }
        self.bootstrap_phase = false;
        attribute(&mut data, name, table)?;
        Ok(data)
    }
}
