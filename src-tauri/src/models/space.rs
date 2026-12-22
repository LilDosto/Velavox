//! Space (community/server) and Role models

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A community space (analogous to a Discord server)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // full model used once sync lands
pub struct Space {
    pub id: Uuid,
    pub name: String,
    pub icon_hash: Option<String>,
    pub owner_id: Uuid,
    pub description: Option<String>,
    pub member_count: u32,
    pub roles: Vec<Role>,
    pub created_at: DateTime<Utc>,
    pub is_owner: bool,
    pub my_roles: Vec<Uuid>,
}

/// Role within a space
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // full model used once sync lands
pub struct Role {
    pub id: Uuid,
    pub space_id: Uuid,
    pub name: String,
    pub color: Option<String>,
    pub permissions: Permissions,
    pub position: i32,
    pub is_default: bool,
}

/// Permission bitfield — defines what a role can do
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Permissions {
    // Visibility
    pub view_channel: bool,
    // Text permissions
    pub send_messages: bool,
    pub read_messages: bool,
    pub manage_messages: bool,
    pub embed_links: bool,
    pub attach_files: bool,
    pub add_reactions: bool,
    pub use_slash_commands: bool,
    pub mention_everyone: bool,
    pub pin_messages: bool,
    // Voice permissions
    pub connect_voice: bool,
    pub speak: bool,
    pub mute_members: bool,
    pub deafen_members: bool,
    pub move_members: bool,
    pub use_voice_activity: bool,
    pub stream_video: bool,
    pub share_screen: bool,
    pub priority_speaker: bool,
    // Channel management
    pub manage_channels: bool,
    pub manage_roles: bool,
    pub manage_webhooks: bool,
    pub manage_invites: bool,
    // Member management
    pub kick_members: bool,
    pub ban_members: bool,
    pub timeout_members: bool,
    pub view_audit_log: bool,
    // Space management
    pub manage_space: bool,
    pub administrator: bool, // Overrides all
}

const PERMISSION_IDS: [&str; 29] = [
    "administrator",
    "view_channel",
    "manage_space",
    "view_audit_log",
    "manage_roles",
    "manage_channels",
    "kick_members",
    "ban_members",
    "timeout_members",
    "manage_invites",
    "manage_webhooks",
    "send_messages",
    "read_messages",
    "manage_messages",
    "embed_links",
    "attach_files",
    "add_reactions",
    "use_slash_commands",
    "mention_everyone",
    "pin_messages",
    "connect_voice",
    "speak",
    "stream_video",
    "share_screen",
    "mute_members",
    "deafen_members",
    "move_members",
    "use_voice_activity",
    "priority_speaker",
];

impl Permissions {
    /// Wire format: sorted list of explicitly enabled permission ids (never expands on `administrator` so deny masks stay exact).
    pub fn enabled_ids(&self) -> Vec<String> {
        PERMISSION_IDS
            .iter()
            .filter(|id| self.has_raw(id))
            .map(|id| id.to_string())
            .collect()
    }

    pub fn has_raw(&self, id: &str) -> bool {
        match id {
            "administrator" => self.administrator,
            "view_channel" => self.view_channel,
            "manage_space" => self.manage_space,
            "view_audit_log" => self.view_audit_log,
            "manage_roles" => self.manage_roles,
            "manage_channels" => self.manage_channels,
            "kick_members" => self.kick_members,
            "ban_members" => self.ban_members,
            "timeout_members" => self.timeout_members,
            "manage_invites" => self.manage_invites,
            "manage_webhooks" => self.manage_webhooks,
            "send_messages" => self.send_messages,
            "read_messages" => self.read_messages,
            "manage_messages" => self.manage_messages,
            "embed_links" => self.embed_links,
            "attach_files" => self.attach_files,
            "add_reactions" => self.add_reactions,
            "use_slash_commands" => self.use_slash_commands,
            "mention_everyone" => self.mention_everyone,
            "pin_messages" => self.pin_messages,
            "connect_voice" => self.connect_voice,
            "speak" => self.speak,
            "stream_video" => self.stream_video,
            "share_screen" => self.share_screen,
            "mute_members" => self.mute_members,
            "deafen_members" => self.deafen_members,
            "move_members" => self.move_members,
            "use_voice_activity" => self.use_voice_activity,
            "priority_speaker" => self.priority_speaker,
            _ => false,
        }
    }

    pub fn set_flag(&mut self, id: &str, value: bool) {
        match id {
            "administrator" => self.administrator = value,
            "view_channel" => self.view_channel = value,
            "manage_space" => self.manage_space = value,
            "view_audit_log" => self.view_audit_log = value,
            "manage_roles" => self.manage_roles = value,
            "manage_channels" => self.manage_channels = value,
            "kick_members" => self.kick_members = value,
            "ban_members" => self.ban_members = value,
            "timeout_members" => self.timeout_members = value,
            "manage_invites" => self.manage_invites = value,
            "manage_webhooks" => self.manage_webhooks = value,
            "send_messages" => self.send_messages = value,
            "read_messages" => self.read_messages = value,
            "manage_messages" => self.manage_messages = value,
            "embed_links" => self.embed_links = value,
            "attach_files" => self.attach_files = value,
            "add_reactions" => self.add_reactions = value,
            "use_slash_commands" => self.use_slash_commands = value,
            "mention_everyone" => self.mention_everyone = value,
            "pin_messages" => self.pin_messages = value,
            "connect_voice" => self.connect_voice = value,
            "speak" => self.speak = value,
            "stream_video" => self.stream_video = value,
            "share_screen" => self.share_screen = value,
            "mute_members" => self.mute_members = value,
            "deafen_members" => self.deafen_members = value,
            "move_members" => self.move_members = value,
            "use_voice_activity" => self.use_voice_activity = value,
            "priority_speaker" => self.priority_speaker = value,
            _ => {}
        }
    }

    pub fn has(&self, id: &str) -> bool {
        if self.administrator {
            return true;
        }
        self.has_raw(id)
    }

    pub fn apply_ids(&mut self, ids: &[String]) {
        for id in ids {
            self.set_flag(id, true);
        }
    }

    /// All permissions enabled (Owner / Administrator bypass).
    pub fn all() -> Self {
        let mut p = Self::default();
        for id in PERMISSION_IDS {
            p.set_flag(id, true);
        }
        p
    }

    /// Baseline fallback when a space has no configured default/member permissions yet.
    pub fn default_member_baseline() -> Self {
        let mut p = Self::default();
        for id in [
            "view_channel",
            "read_messages",
            "send_messages",
            "connect_voice",
            "speak",
            "stream_video",
            "share_screen",
            "add_reactions",
            "attach_files",
            "embed_links",
            "use_slash_commands",
        ] {
            p.set_flag(id, true);
        }
        p
    }

    /// Bitwise OR assignment: `self |= other`.
    pub fn bitor_assign(&mut self, other: &Permissions) {
        for id in PERMISSION_IDS {
            if other.has_raw(id) {
                self.set_flag(id, true);
            }
        }
    }

    /// Bitwise AND-NOT assignment: `self &= !deny`.
    pub fn bitand_not_assign(&mut self, deny: &Permissions) {
        for id in PERMISSION_IDS {
            if deny.has_raw(id) {
                self.set_flag(id, false);
            }
        }
    }
}

/// 5 adımlı Discord kanal izin çözümleme motoru:
/// 1. Sunucu sahibi / ADMINISTRATOR bypass
/// 2. Temel sunucu izinleri (`@everyone` OR kullanıcının tüm rolleri)
/// 3. `@everyone` kanal overwrite'ı (Deny sonra Allow)
/// 4. Rol bazlı kanal overwrite'ları (tüm rollerin Deny OR'u, ardından Allow OR'u)
/// 5. Üye bazlı kanal overwrite'ı (Deny sonra Allow) + aktif timeout kesintisi
pub fn resolve_channel_permissions(
    is_owner: bool,
    space_id: &Uuid,
    user_id: &Uuid,
    user_role_ids: &[Uuid],
    all_roles: &[Role],
    channel_overrides: &[crate::models::channel::PermissionOverride],
    is_timed_out: bool,
) -> Permissions {
    let everyone_role = all_roles
        .iter()
        .find(|r| r.is_default || r.name == "@everyone");
    let everyone_id = everyone_role.map(|r| r.id);

    let has_admin = is_owner
        || everyone_role.is_some_and(|r| r.permissions.administrator)
        || all_roles
            .iter()
            .any(|r| user_role_ids.contains(&r.id) && r.permissions.administrator);

    // Adım 1: Sunucu Sahibi & ADMINISTRATOR Bypass
    if has_admin {
        return Permissions::all();
    }

    // Adım 2: Temel Sunucu İzinleri (@everyone + üyenin rolleri OR ile birleştirilir)
    let mut perms = Permissions::default();
    if let Some(ev) = everyone_role {
        perms.bitor_assign(&ev.permissions);
    }
    for role in all_roles {
        if user_role_ids.contains(&role.id) {
            perms.bitor_assign(&role.permissions);
        }
    }
    if perms.enabled_ids().is_empty() {
        perms = Permissions::default_member_baseline();
    }
    // Eski rollerden miras: `read_messages` veya `connect_voice` açıksa ve `view_channel` henüz yazılmamışsa varsayılan görünürlük ver
    if !perms.view_channel && (perms.read_messages || perms.connect_voice) {
        perms.view_channel = true;
    }

    if !channel_overrides.is_empty() {
        use crate::models::channel::OverrideTarget;

        // Adım 3: @everyone Kanal Geçersiz Kılma (önce Deny, sonra Allow)
        if let Some(ev_ov) = channel_overrides.iter().find(|ov| {
            ov.target_type == OverrideTarget::Role
                && (everyone_id.is_some_and(|eid| ov.target_id == eid) || ov.target_id == *space_id)
        }) {
            perms.bitand_not_assign(&ev_ov.deny);
            perms.bitor_assign(&ev_ov.allow);
        }

        // Adım 4: Rol Bazlı Kanal Geçersiz Kılma (@everyone hariç; tüm rollerin Deny OR'u, sonra Allow OR'u)
        let mut roles_deny = Permissions::default();
        let mut roles_allow = Permissions::default();
        for ov in channel_overrides {
            if ov.target_type != OverrideTarget::Role {
                continue;
            }
            if everyone_id.is_some_and(|eid| ov.target_id == eid) || ov.target_id == *space_id {
                continue;
            }
            if user_role_ids.contains(&ov.target_id) {
                roles_deny.bitor_assign(&ov.deny);
                roles_allow.bitor_assign(&ov.allow);
            }
        }
        perms.bitand_not_assign(&roles_deny);
        perms.bitor_assign(&roles_allow);

        // Adım 5: Üye Bazlı Kanal Geçersiz Kılma (en yüksek öncelik)
        if let Some(member_ov) = channel_overrides
            .iter()
            .find(|ov| ov.target_type == OverrideTarget::Member && ov.target_id == *user_id)
        {
            perms.bitand_not_assign(&member_ov.deny);
            perms.bitor_assign(&member_ov.allow);
        }
    }

    if is_timed_out {
        for id in [
            "send_messages",
            "add_reactions",
            "attach_files",
            "speak",
            "stream_video",
            "share_screen",
        ] {
            perms.set_flag(id, false);
        }
    }

    perms
}

/// Rol pozisyon hiyerarşisi kontrolü (Discord kuralı):
/// Sunucu sahibi her zaman en üsttedir; yönetici dahil kimse sunucu sahibine veya
/// kendisinden yüksek/eşit pozisyondaki bir üyeye moderasyon uygulayamaz.
pub fn can_actor_outrank(
    is_actor_owner: bool,
    is_target_owner: bool,
    actor_role_ids: &[Uuid],
    target_role_ids: &[Uuid],
    all_roles: &[Role],
) -> bool {
    if is_target_owner {
        return false;
    }
    if is_actor_owner {
        return true;
    }
    let actor_highest = all_roles
        .iter()
        .filter(|r| actor_role_ids.contains(&r.id))
        .map(|r| r.position)
        .max()
        .unwrap_or(0);
    let target_highest = all_roles
        .iter()
        .filter(|r| target_role_ids.contains(&r.id))
        .map(|r| r.position)
        .max()
        .unwrap_or(0);
    actor_highest > target_highest
}

/// Invite link
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // full model used once sync lands
pub struct Invite {
    pub id: Uuid,
    pub code: String,
    pub space_id: Uuid,
    pub creator_id: Uuid,
    pub role_id: Option<Uuid>,
    pub max_uses: Option<u32>,
    pub used_count: u32,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Whether this invite has channel-scope restriction
    pub channel_scope: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::channel::{OverrideTarget, PermissionOverride};

    fn make_role(id: Uuid, space_id: Uuid, name: &str, is_default: bool, ids: &[&str]) -> Role {
        let mut perms = Permissions::default();
        perms.apply_ids(&ids.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        Role {
            id,
            space_id,
            name: name.into(),
            color: None,
            permissions: perms,
            position: if is_default { 0 } else { 1 },
            is_default,
        }
    }

    fn make_override(target_type: OverrideTarget, target_id: Uuid, allow: &[&str], deny: &[&str]) -> PermissionOverride {
        let mut a = Permissions::default();
        a.apply_ids(&allow.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        let mut d = Permissions::default();
        d.apply_ids(&deny.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        PermissionOverride { target_id, target_type, allow: a, deny: d }
    }

    #[test]
    fn resolve_channel_permissions_vip_overrides_everyone_deny_and_admin_bypasses() {
        let space_id = Uuid::new_v4();
        let everyone_id = Uuid::new_v4();
        let vip_id = Uuid::new_v4();
        let admin_id = Uuid::new_v4();

        let vip_user = Uuid::new_v4();
        let normal_user = Uuid::new_v4();
        let admin_user = Uuid::new_v4();
        let owner_user = Uuid::new_v4();

        let roles = vec![
            make_role(everyone_id, space_id, "@everyone", true, &["view_channel", "read_messages", "send_messages", "connect_voice", "speak"]),
            make_role(vip_id, space_id, "VIP", false, &[]),
            make_role(admin_id, space_id, "Admin", false, &["administrator"]),
        ];

        let overrides = vec![
            make_override(OverrideTarget::Role, everyone_id, &[], &["view_channel", "connect_voice", "read_messages"]),
            make_override(OverrideTarget::Role, vip_id, &["view_channel", "connect_voice", "read_messages"], &[]),
        ];

        let vip_perms = resolve_channel_permissions(false, &space_id, &vip_user, &[vip_id], &roles, &overrides, false);
        assert!(vip_perms.has("view_channel"));
        assert!(vip_perms.has("connect_voice"));

        let normal_perms = resolve_channel_permissions(false, &space_id, &normal_user, &[], &roles, &overrides, false);
        assert!(!normal_perms.has("view_channel"));
        assert!(!normal_perms.has("connect_voice"));

        let admin_perms = resolve_channel_permissions(false, &space_id, &admin_user, &[admin_id], &roles, &overrides, false);
        assert!(admin_perms.has("view_channel"));
        assert!(admin_perms.has("connect_voice"));

        let owner_perms = resolve_channel_permissions(true, &space_id, &owner_user, &[], &roles, &overrides, false);
        assert!(owner_perms.has("view_channel"));
        assert!(owner_perms.has("connect_voice"));
    }

    #[test]
    fn resolve_channel_permissions_member_override_has_highest_priority() {
        let space_id = Uuid::new_v4();
        let everyone_id = Uuid::new_v4();
        let vip_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();

        let roles = vec![
            make_role(everyone_id, space_id, "@everyone", true, &["view_channel", "connect_voice"]),
            make_role(vip_id, space_id, "VIP", false, &[]),
        ];
        let overrides = vec![
            make_override(OverrideTarget::Role, everyone_id, &[], &["view_channel", "connect_voice"]),
            make_override(OverrideTarget::Role, vip_id, &["view_channel", "connect_voice"], &[]),
            make_override(OverrideTarget::Member, member_id, &[], &["connect_voice"]),
        ];

        let perms = resolve_channel_permissions(false, &space_id, &member_id, &[vip_id], &roles, &overrides, false);
        assert!(perms.has("view_channel"));
        assert!(!perms.has("connect_voice"));
    }

    #[test]
    fn enabled_ids_does_not_expand_administrator_flag() {
        let mut p = Permissions::default();
        p.administrator = true;
        assert_eq!(p.enabled_ids(), vec!["administrator".to_string()]);
        assert!(p.has("view_channel"));
    }

    #[test]
    fn role_hierarchy_enforces_strict_rank_order_and_owner_supremacy() {
        let space_id = Uuid::new_v4();
        let high_id = Uuid::new_v4();
        let mid_id = Uuid::new_v4();
        let low_id = Uuid::new_v4();

        let mut high = make_role(high_id, space_id, "Admin", false, &["administrator"]);
        high.position = 10;
        let mut mid = make_role(mid_id, space_id, "Mod", false, &["move_members"]);
        mid.position = 5;
        let mut low = make_role(low_id, space_id, "Member", false, &[]);
        low.position = 1;
        let roles = vec![high, mid, low];

        // Sahip herkesi yönetebilir (Admin dahil), ancak sahibe kimse müdahale edemez
        assert!(can_actor_outrank(true, false, &[], &[high_id], &roles));
        assert!(!can_actor_outrank(false, true, &[high_id], &[], &roles));

        // Yüksek pozisyon düşük pozisyonu yönetebilir; eşit veya düşük yönetemez
        assert!(can_actor_outrank(false, false, &[mid_id], &[low_id], &roles));
        assert!(!can_actor_outrank(false, false, &[mid_id], &[mid_id], &roles));
        assert!(!can_actor_outrank(false, false, &[mid_id], &[high_id], &roles));
    }
}
