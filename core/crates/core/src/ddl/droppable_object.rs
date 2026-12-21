use super::DdlOperation;
use crate::meta::ObjectKind;

/// An object other than a table that a drop names by a keyword of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DroppableObject {
    View,
    MaterializedView,
    ForeignTable,
    Sequence,
    Function,
    Procedure,
    Trigger,
    Package,
    PackageBody,
    Type,
    TypeBody,
    Synonym,
    DbLink,
}

impl DroppableObject {
    pub const ALL: [Self; 13] = [
        Self::View,
        Self::MaterializedView,
        Self::ForeignTable,
        Self::Sequence,
        Self::Function,
        Self::Procedure,
        Self::Trigger,
        Self::Package,
        Self::PackageBody,
        Self::Type,
        Self::TypeBody,
        Self::Synonym,
        Self::DbLink,
    ];

    /// The object a sidebar row of `kind` is, when it is one of these.
    pub fn of(kind: ObjectKind) -> Option<Self> {
        match kind {
            ObjectKind::View => Some(Self::View),
            ObjectKind::MaterializedView => Some(Self::MaterializedView),
            ObjectKind::ForeignTable => Some(Self::ForeignTable),
            ObjectKind::Sequence => Some(Self::Sequence),
            ObjectKind::Function => Some(Self::Function),
            ObjectKind::Procedure => Some(Self::Procedure),
            ObjectKind::Trigger => Some(Self::Trigger),
            ObjectKind::Package => Some(Self::Package),
            ObjectKind::PackageBody => Some(Self::PackageBody),
            ObjectKind::Type => Some(Self::Type),
            ObjectKind::TypeBody => Some(Self::TypeBody),
            ObjectKind::Synonym => Some(Self::Synonym),
            ObjectKind::DbLink => Some(Self::DbLink),
            _ => None,
        }
    }

    /// The word after DROP in standard SQL.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::View => "VIEW",
            Self::MaterializedView => "MATERIALIZED VIEW",
            Self::ForeignTable => "FOREIGN TABLE",
            Self::Sequence => "SEQUENCE",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Trigger => "TRIGGER",
            Self::Package => "PACKAGE",
            Self::PackageBody => "PACKAGE BODY",
            Self::Type => "TYPE",
            Self::TypeBody => "TYPE BODY",
            Self::Synonym => "SYNONYM",
            Self::DbLink => "DATABASE LINK",
        }
    }

    pub fn operation(self) -> DdlOperation {
        match self {
            Self::View => DdlOperation::DropView,
            Self::MaterializedView => DdlOperation::DropMaterializedView,
            Self::ForeignTable => DdlOperation::DropForeignTable,
            Self::Sequence => DdlOperation::DropSequence,
            Self::Function => DdlOperation::DropFunction,
            Self::Procedure => DdlOperation::DropProcedure,
            Self::Trigger => DdlOperation::DropTrigger,
            Self::Package => DdlOperation::DropPackage,
            Self::PackageBody => DdlOperation::DropPackageBody,
            Self::Type => DdlOperation::DropType,
            Self::TypeBody => DdlOperation::DropTypeBody,
            Self::Synonym => DdlOperation::DropSynonym,
            Self::DbLink => DdlOperation::DropDbLink,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_kinds_a_drop_names_by_their_own_keyword_are_droppable_objects() {
        let kinds = [
            ObjectKind::View,
            ObjectKind::MaterializedView,
            ObjectKind::ForeignTable,
            ObjectKind::Sequence,
            ObjectKind::Function,
            ObjectKind::Procedure,
            ObjectKind::Trigger,
            ObjectKind::Package,
            ObjectKind::PackageBody,
            ObjectKind::Type,
            ObjectKind::TypeBody,
            ObjectKind::Synonym,
            ObjectKind::DbLink,
        ];

        assert_eq!(kinds.map(DroppableObject::of), DroppableObject::ALL.map(Some));
        for kind in [ObjectKind::Table, ObjectKind::PartitionedTable, ObjectKind::Dictionary] {
            assert_eq!(DroppableObject::of(kind), None, "{kind:?}");
        }
    }
}
