//! Ped Shared Assets (`viper_ped_shared_assets` v0.1.0):
//! Share Jason and Lucia's wallet cash, bank balance, owned weapons & ammo,
//! max health / armor / fitness attributes, and last personal vehicle when
//! playing as a swapped pedestrian (e.g. via Character Swap or Appearance Menu).
//!
//! ## How It Works
//! When GTA VI switches the player to a pedestrian entity via `CHANGE_PLAYER_PED`,
//! that pedestrian ped starts with its own fresh inventory (empty wallet/bank, no
//! weapons, default ped health & attributes). This mod continuously snapshots Jason
//! and Lucia while you play as them (and locates their live ped in the world when
//! spawned) and mirrors those assets onto your active pedestrian ped:
//! - **Wallet & Bank Balance**: Bidirectional `CURRENCY_CASH` inventory sync across
//!   the verified GTA VI 1.0.2.1 wallet (`0x96F2_DE61`) and bank (`0x545A_A73A` etc.)
//!   slots, so spending or earning money as a pedestrian stays in sync with Jason/Lucia.
//! - **Owned Weapons & Ammo**: Automatically copies all owned weapons & exact ammo
//!   counts onto the pedestrian on swap, and syncs newly picked-up weapons back when
//!   you return to Jason/Lucia.
//! - **Max Health, Armor & Attributes**: Copies max health, current health, body
//!   armor items, and ped attribute ranks (Health, Stamina, Strength, Grit, Shooting,
//!   etc.) onto the pedestrian.
//! - **Last Protagonist Vehicle**: Tracks Jason & Lucia's last driven (or saved)
//!   vehicle including paint tint, customisation items, and power tuning, and lets
//!   you summon it at any time as a pedestrian.
//!
//! ## Honest Engine Limitations
//! Native GTA VI garage interiors and certain story/property triggers hardcode
//! `model == Jason || model == Lucia` checks inside RAGE script. Those script-gated
//! garage UIs still require being Jason or Lucia, though you can summon and drive
//! their saved vehicle anywhere as a pedestrian. Some ambient pedestrian archetypes
//! also lack a bank-account inventory container; in that case wallet cash still
//! syncs cleanly while the protagonist's bank balance remains tracked in the menu.

#![no_std]

extern crate alloc;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::commands::Args;
use viper::items::Item;
use viper::menu::{Event, Menu, MenuHandler, Page, Row};
use viper::schedule::Flow;
use viper::weapons::HANDS;
use viper::{Error, Game, Mod, Model, Ped, Result, Vehicle, Weapon};

viper::register!(register);

const JASON_MODEL: Model = Model::from_hash(0xFBF1_DAE4_1545_B75D);
const LUCIA_MODEL: Model = Model::from_hash(0x6B13_B6B4_3F95_9856);

const MAX_BALANCE: i64 = 2_000_000_000;
const TICK_MS: u64 = 250;
/// Grace ticks after writing pedestrian currency before reading back deltas,
/// because GTA VI inventory transactions settle on a subsequent frame.
const SETTLE_TICKS: u8 = 4;

// Menu page & row indices.
const PAGE_MAIN: u32 = 0;

const ROW_MASTER: usize = 0;
const ROW_SOURCE: usize = 1;
const ROW_SYNC_MONEY: usize = 2;
const ROW_SYNC_WEAPONS: usize = 3;
const ROW_SYNC_STATS: usize = 4;
const ROW_COPY_WEAPONS: usize = 5;
const ROW_SYNC_ALL_NOW: usize = 6;
const ROW_SUMMON_VEH: usize = 7;
const ROW_SAVE_VEH: usize = 8;
const ROW_STATUS: usize = 9;

// Verified GTA VI 1.0.2.1 ePedAttribute indices to mirror onto pedestrians.
const SYNCED_ATTRIBUTES: &[i32] = &[
    0,  // PA_Health
    1,  // PA_Stamina
    2,  // PA_MeleeStamina
    3,  // PA_SpecialAbility
    19, // MTR_Strength
    20, // MTR_Grit
    24, // PA_HealthRegeneration
    25, // PA_StaminaRegeneration
    26, // PA_MeleeStaminaRegeneration
    27, // PA_SpecialAbilityRegeneration
    29, // SA_BodyMuscle
    30, // PA_HealthMax
    31, // PA_StaminaMax
    32, // PA_MeleeStaminaMax
    33, // PA_SpecialAbilityMax
    35, // PA_ShootingSkill
];

/// Verified GTA VI 1.0.2.1 low-level inventory currency & native helpers.
mod engine {
    use core::ptr;
    use viper::commands::Args;
    use viper::{Error, Game, Result, ScriptHandle};

    // Currency item definition hash: joaat("CURRENCY_CASH")
    pub const CURRENCY_CASH: u32 = 0x7C40_7083;

    // Verified CURRENCY_CASH inventory slot hashes (build 1.0.2.1)
    pub const SLOT_BANK_PRIMARY: u32 = 0x545A_A73A;
    pub const SLOT_BANK_SECONDARY: u32 = 0x0606_76CB;
    pub const SLOT_BANK_ALT: u32 = 0x3CC9_BCDC;
    pub const SLOT_BANK_ALT2: u32 = 0x54A4_FBDB;
    pub const SLOT_WALLET_CASH: u32 = 0x96F2_DE61;

    pub const BANK_SLOTS: [u32; 4] = [
        SLOT_BANK_PRIMARY,
        SLOT_BANK_SECONDARY,
        SLOT_BANK_ALT,
        SLOT_BANK_ALT2,
    ];

    // Entity / Inventory RVAs (game_scarlett_master.exe 1.0.2.1)
    const RVA_INVENTORY_GET: usize = 0x050A_B0D0;
    const RVA_INV_SLOT_ITEM_COUNT: usize = 0x00B1_EF00;
    const RVA_INV_IS_UNIFIED_CURRENCY: usize = 0x00B7_CB20;
    const RVA_SLOT_REGISTRY_FIND: usize = 0x0333_8D40;
    const RVA_INV_BEGIN_TXN: usize = 0x02EC_2410;
    const RVA_INV_FIND_PLACEMENTS_ADD: usize = 0x008F_8C70;
    const RVA_INV_FIND_PLACEMENTS_REMOVE: usize = 0x02EC_22C0;
    const RVA_INV_ADD_OP_CTOR: usize = 0x02EB_A520;
    const RVA_INV_TXN_ADD: usize = 0x015A_4F20;
    const RVA_INV_ADD_OP_DTOR: usize = 0x00BF_E920;
    const RVA_INV_TXN_REMOVE: usize = 0x01D8_2990;
    const RVA_INV_SUBMIT_TXN: usize = 0x00DA_ABA0;
    const RVA_GAME_FREE: usize = 0x04D9_C130;
    const RVA_INV_TXN_NONE: usize = 0x0AB3_CD80;
    const RVA_ZERO_GUID: usize = 0x0ABB_6900;

    // Verified native hashes (build 1.0.2.1)
    pub const NATIVE_VI_GET_SECONDARY_PLAYER_PED: u64 = 0xDA47_D31E_9BE2_9968;
    pub const NATIVE_GET_ATTRIBUTE_RANK: u64 = 0xD6FB_F21F_5B37_1DC1;
    pub const NATIVE_SET_ATTRIBUTE_BASE_RANK: u64 = 0xA2B8_2B1A_A25E_D1FD;
    pub const NATIVE_SET_VEHICLE_IS_STOLEN: u64 = 0x200D_A365_93CD_037E;
    pub const NATIVE_SET_VEHICLE_HAS_BEEN_OWNED_BY_PLAYER: u64 = 0x12C6_863A_44A5_C057;
    pub const NATIVE_SET_VEHICLE_IS_CONSIDERED_BY_PLAYER: u64 = 0x93A7_DA1A_AB7F_F2C7;
    pub const NATIVE_SET_VEHICLE_CAN_SAVE_IN_GARAGE: u64 = 0x644F_AD83_099B_CA80;
    pub const NATIVE_SET_VEHICLE_NEEDS_TO_BE_HOTWIRED: u64 = 0xE0EF_4FFB_6A7C_23C7;
    pub const NATIVE_SET_VEHICLE_DOORS_LOCKED: u64 = 0xF8A2_AA26_6908_7595;
    pub const NATIVE_SET_VEHICLE_DOORS_LOCKED_FOR_ALL_PLAYERS: u64 = 0x56B7_0723_DC7E_6882;
    pub const NATIVE_SET_VEHICLE_ALARM: u64 = 0xAF1B_44AD_E11A_2AB3;

    const ENTITY_ID_OFFSET: usize = 0x9C;
    const INV_TXN_OBJECT_OFFSET: usize = 0x198;
    const TXN_OP_COUNT_OFFSET: usize = 0x16C;

    const ITEM_ADD_REASON: u32 = 0xBC94_03C8;
    const ITEM_REMOVE_REASON: u32 = 0x3B8F_078A;

    const REMOVE_OP_SIZE: usize = 0x40;
    const REMOVE_OP_REASON: usize = 0x10;
    const REMOVE_OP_KEY: usize = 0x18;
    const REMOVE_OP_COUNT: usize = 0x28;
    const REMOVE_OP_HASH: usize = 0x30;

    #[inline]
    fn plausible(p: usize) -> bool {
        p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_FFFF
    }

    #[inline]
    fn addr(rva: usize) -> usize {
        viper::hooks::game_base().wrapping_add(rva)
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Placement {
        key_lo: u64,
        key_hi: u64,
        item_key_lo: u64,
        item_key_hi: u64,
        amount: i64,
        _pad28: u64,
        slot_id: u32,
        _pad34: u32,
    }

    const _: () = assert!(core::mem::size_of::<Placement>() == 0x38);

    impl Placement {
        const ZERO: Self = Self {
            key_lo: 0,
            key_hi: 0,
            item_key_lo: 0,
            item_key_hi: 0,
            amount: 0,
            _pad28: 0,
            slot_id: 0,
            _pad34: 0,
        };
    }

    #[repr(C, align(16))]
    struct PlacementVec {
        capacity: u32,
        count: u32,
        data: *mut Placement,
        inline_buf: [Placement; 4],
    }

    impl PlacementVec {
        fn new() -> Self {
            Self {
                capacity: 4,
                count: 0,
                data: ptr::null_mut(),
                inline_buf: [Placement::ZERO; 4],
            }
        }

        fn init_inline(&mut self) {
            self.capacity = 4;
            self.count = 0;
            self.data = self.inline_buf.as_mut_ptr();
        }

        unsafe fn cleanup(&mut self) {
            let inline_ptr = self.inline_buf.as_mut_ptr();
            if !self.data.is_null() && self.data != inline_ptr {
                let free_fn: extern "C" fn(*mut Placement) =
                    core::mem::transmute(addr(RVA_GAME_FREE));
                free_fn(self.data);
            }
            self.data = inline_ptr;
            self.count = 0;
            self.capacity = 4;
        }
    }

    #[repr(C, align(16))]
    struct AddOpBuf([u8; 0x240]);

    #[repr(C, align(16))]
    struct RemoveOpBuf([u8; REMOVE_OP_SIZE]);

    #[repr(C, align(16))]
    struct Guid16([u8; 16]);

    /// Returns the inventory pointer for a live ped address (`ped.entity().address()`).
    pub fn inventory_for_ped_addr(ped_addr: usize) -> Option<usize> {
        if !plausible(ped_addr) {
            return None;
        }
        unsafe {
            let entity_id = ptr::read_unaligned((ped_addr + ENTITY_ID_OFFSET) as *const u32);
            if entity_id == 0 {
                return None;
            }
            let inv_get: extern "C" fn(u32) -> usize =
                core::mem::transmute(addr(RVA_INVENTORY_GET));
            let inv = inv_get(entity_id);
            if plausible(inv) { Some(inv) } else { None }
        }
    }

    pub fn is_unified_currency(inv: usize) -> bool {
        if !plausible(inv) {
            return false;
        }
        unsafe {
            let f: extern "C" fn(usize) -> u8 =
                core::mem::transmute(addr(RVA_INV_IS_UNIFIED_CURRENCY));
            f(inv) != 0
        }
    }

    pub fn read_slot_balance(inv: usize, slot_hash: u32) -> i64 {
        if !plausible(inv) {
            return 0;
        }
        unsafe {
            let f: extern "C" fn(usize, u32, u32) -> i64 =
                core::mem::transmute(addr(RVA_INV_SLOT_ITEM_COUNT));
            f(inv, CURRENCY_CASH, slot_hash)
        }
    }

    pub fn read_bank_balance(inv: usize) -> i64 {
        if is_unified_currency(inv) {
            return read_slot_balance(inv, SLOT_WALLET_CASH);
        }
        let mut total: i64 = 0;
        for &slot in &BANK_SLOTS {
            total = total.saturating_add(read_slot_balance(inv, slot));
        }
        total
    }

    unsafe fn resolve_txn_obj(inv: usize) -> usize {
        let q = ptr::read_unaligned((inv + INV_TXN_OBJECT_OFFSET) as *const usize);
        if plausible(q) { q } else { inv }
    }

    pub fn add_currency_to_slot(inv: usize, slot_hash: u32, amount: i64) -> Result<i64> {
        if amount <= 0 {
            return Err(Error::InvalidArgument("amount must be > 0"));
        }
        if !plausible(inv) {
            return Err(Error::NoInventory);
        }
        unsafe {
            let txn_obj = resolve_txn_obj(inv);
            let find_slot: extern "C" fn(u32) -> usize =
                core::mem::transmute(addr(RVA_SLOT_REGISTRY_FIND));
            let slot_ptr = find_slot(slot_hash);
            if !plausible(slot_ptr) {
                return Err(Error::NotFound);
            }

            let begin_txn: extern "C" fn(usize, u32, u8) -> usize =
                core::mem::transmute(addr(RVA_INV_BEGIN_TXN));
            let mut txn = begin_txn(txn_obj, ITEM_ADD_REASON, 0);
            if !plausible(txn) {
                return Err(Error::Refused("failed to begin inventory transaction"));
            }

            let mut placements = PlacementVec::new();
            placements.init_inline();

            let find_add: extern "C" fn(usize, u32, i64, *mut PlacementVec, usize, usize) -> u8 =
                core::mem::transmute(addr(RVA_INV_FIND_PLACEMENTS_ADD));
            let ok = find_add(txn_obj, CURRENCY_CASH, amount, &mut placements, slot_ptr, 0);

            let mut queued_amount: i64 = 0;
            if ok != 0 && placements.count > 0 && !placements.data.is_null() {
                let add_op_ctor: extern "C" fn(
                    *mut u8,
                    u32,
                    i64,
                    *const Placement,
                    u32,
                    u8,
                    u32,
                    *const Guid16,
                    u64,
                    u8,
                ) = core::mem::transmute(addr(RVA_INV_ADD_OP_CTOR));
                let txn_add: extern "C" fn(usize, *mut u8, u8) -> u8 =
                    core::mem::transmute(addr(RVA_INV_TXN_ADD));
                let add_op_dtor: extern "C" fn(*mut u8) =
                    core::mem::transmute(addr(RVA_INV_ADD_OP_DTOR));

                let zero_guid =
                    Guid16(ptr::read_unaligned(addr(RVA_ZERO_GUID) as *const [u8; 16]));
                let n = placements.count as usize;
                for i in 0..n {
                    let p = placements.data.add(i);
                    let entry = *p;
                    if entry.slot_id == 0
                        || entry.key_lo == 0
                        || entry.key_hi == 0
                        || entry.amount <= 0
                    {
                        continue;
                    }
                    let mut op = AddOpBuf([0u8; 0x240]);
                    add_op_ctor(
                        op.0.as_mut_ptr(),
                        CURRENCY_CASH,
                        entry.amount,
                        p,
                        entry.slot_id,
                        0,
                        ITEM_ADD_REASON,
                        &zero_guid,
                        0,
                        1,
                    );
                    if txn_add(txn, op.0.as_mut_ptr(), 0) != 0 {
                        queued_amount = queued_amount.saturating_add(entry.amount);
                    }
                    add_op_dtor(op.0.as_mut_ptr());
                }
            }

            let op_count = ptr::read_unaligned((txn + TXN_OP_COUNT_OFFSET) as *const u32);
            let none_id = ptr::read_unaligned(addr(RVA_INV_TXN_NONE) as *const u32);
            let mut out_txn_id = none_id;

            if op_count > 0 {
                let submit: extern "C" fn(usize, *mut u32, *mut usize) =
                    core::mem::transmute(addr(RVA_INV_SUBMIT_TXN));
                submit(txn_obj, &mut out_txn_id, &mut txn);
            } else {
                let vtbl = ptr::read_unaligned(txn as *const usize);
                if plausible(vtbl) {
                    let dtor: extern "C" fn(usize, u32) =
                        core::mem::transmute(ptr::read_unaligned((vtbl + 0x18) as *const usize));
                    dtor(txn, 1);
                }
            }

            placements.cleanup();

            if op_count > 0 && out_txn_id != none_id {
                Ok(queued_amount)
            } else {
                Err(Error::Refused("slot refused currency deposit"))
            }
        }
    }

    pub fn remove_currency_from_slot(inv: usize, slot_hash: u32, amount: i64) -> Result<i64> {
        if amount <= 0 {
            return Err(Error::InvalidArgument("amount must be > 0"));
        }
        if !plausible(inv) {
            return Err(Error::NoInventory);
        }
        unsafe {
            let txn_obj = resolve_txn_obj(inv);
            let find_slot: extern "C" fn(u32) -> usize =
                core::mem::transmute(addr(RVA_SLOT_REGISTRY_FIND));
            let slot_ptr = find_slot(slot_hash);
            if !plausible(slot_ptr) {
                return Err(Error::NotFound);
            }

            let mut placements = PlacementVec::new();
            placements.init_inline();

            let find_rem: extern "C" fn(usize, u32, i64, *mut PlacementVec, usize, usize) -> u8 =
                core::mem::transmute(addr(RVA_INV_FIND_PLACEMENTS_REMOVE));
            let ok = find_rem(txn_obj, CURRENCY_CASH, amount, &mut placements, slot_ptr, 0);
            if ok == 0 || placements.count == 0 || placements.data.is_null() {
                placements.cleanup();
                return Err(Error::Refused("no currency found in slot to withdraw"));
            }

            let begin_txn: extern "C" fn(usize, u32, u8) -> usize =
                core::mem::transmute(addr(RVA_INV_BEGIN_TXN));
            let mut txn = begin_txn(txn_obj, ITEM_REMOVE_REASON, 0);
            if !plausible(txn) {
                placements.cleanup();
                return Err(Error::Refused("failed to begin withdraw transaction"));
            }

            let txn_remove: extern "C" fn(usize, *mut u8, u8) -> u8 =
                core::mem::transmute(addr(RVA_INV_TXN_REMOVE));

            let mut queued_amount: i64 = 0;
            let n = placements.count as usize;
            for i in 0..n {
                let entry = *placements.data.add(i);
                if entry.slot_id == 0
                    || entry.key_lo == 0
                    || entry.key_hi == 0
                    || entry.item_key_lo == 0
                    || entry.item_key_hi == 0
                    || entry.amount <= 0
                {
                    continue;
                }
                let mut op = RemoveOpBuf([0u8; REMOVE_OP_SIZE]);
                let base = op.0.as_mut_ptr();
                ptr::write_unaligned(base.add(REMOVE_OP_REASON) as *mut u32, ITEM_REMOVE_REASON);
                ptr::write_unaligned(
                    base.add(REMOVE_OP_KEY) as *mut [u64; 2],
                    [entry.item_key_lo, entry.item_key_hi],
                );
                ptr::write_unaligned(base.add(REMOVE_OP_COUNT) as *mut i64, entry.amount);
                ptr::write_unaligned(base.add(REMOVE_OP_HASH) as *mut u32, CURRENCY_CASH);
                if txn_remove(txn, base, 0) != 0 {
                    queued_amount = queued_amount.saturating_add(entry.amount);
                }
            }

            let op_count = ptr::read_unaligned((txn + TXN_OP_COUNT_OFFSET) as *const u32);
            let none_id = ptr::read_unaligned(addr(RVA_INV_TXN_NONE) as *const u32);
            let mut out_txn_id = none_id;

            if op_count > 0 {
                let submit: extern "C" fn(usize, *mut u32, *mut usize) =
                    core::mem::transmute(addr(RVA_INV_SUBMIT_TXN));
                submit(txn_obj, &mut out_txn_id, &mut txn);
            } else {
                let vtbl = ptr::read_unaligned(txn as *const usize);
                if plausible(vtbl) {
                    let dtor: extern "C" fn(usize, u32) =
                        core::mem::transmute(ptr::read_unaligned((vtbl + 0x18) as *const usize));
                    dtor(txn, 1);
                }
            }

            placements.cleanup();

            if op_count > 0 && out_txn_id != none_id {
                Ok(queued_amount)
            } else {
                Err(Error::Refused("slot refused currency withdrawal"))
            }
        }
    }

    pub fn set_slot_balance(inv: usize, slot_hash: u32, target: i64) -> Result<i64> {
        let clamped = target.clamp(0, super::MAX_BALANCE);
        let current = read_slot_balance(inv, slot_hash);
        let delta = clamped - current;
        if delta > 0 {
            let _ = add_currency_to_slot(inv, slot_hash, delta)?;
        } else if delta < 0 {
            let _ = remove_currency_from_slot(inv, slot_hash, -delta)?;
        }
        Ok(clamped)
    }

    pub fn add_currency_to_bank(inv: usize, amount: i64) -> Result<i64> {
        if amount <= 0 {
            return Err(Error::InvalidArgument("amount must be > 0"));
        }
        if is_unified_currency(inv) {
            return add_currency_to_slot(inv, SLOT_WALLET_CASH, amount);
        }
        let mut remaining = amount;
        let mut added: i64 = 0;
        let mut last_err = Error::Refused("slot refused currency deposit");
        for &slot in &BANK_SLOTS {
            if remaining <= 0 {
                break;
            }
            match add_currency_to_slot(inv, slot, remaining) {
                Ok(n) if n > 0 => {
                    added = added.saturating_add(n);
                    remaining = remaining.saturating_sub(n);
                }
                Ok(_) => {}
                Err(e) => last_err = e,
            }
        }
        if added > 0 { Ok(added) } else { Err(last_err) }
    }

    pub fn set_bank_balance(inv: usize, target: i64) -> Result<i64> {
        let clamped = target.clamp(0, super::MAX_BALANCE);
        if is_unified_currency(inv) {
            return set_slot_balance(inv, SLOT_WALLET_CASH, clamped);
        }
        let current = read_bank_balance(inv);
        let delta = clamped - current;
        if delta > 0 {
            let _ = add_currency_to_bank(inv, delta)?;
        } else if delta < 0 {
            let mut to_remove = -delta;
            for &slot in &BANK_SLOTS {
                if to_remove <= 0 {
                    break;
                }
                let bal = read_slot_balance(inv, slot);
                if bal > 0 {
                    let take = bal.min(to_remove);
                    let removed = remove_currency_from_slot(inv, slot, take)?;
                    to_remove = to_remove.saturating_sub(removed);
                }
            }
        }
        Ok(clamped)
    }

    pub fn get_attribute_rank(g: &Game<'_>, ped_handle: ScriptHandle, attr: i32) -> Option<i32> {
        let mut a = Args::new();
        a.handle(ped_handle).i32(attr);
        // SAFETY: ATTRIBUTE::GET_ATTRIBUTE_RANK(Ped, int) -> int
        unsafe { g.call_by_hash(NATIVE_GET_ATTRIBUTE_RANK, &a, 1) }.map(|r| r.i32())
    }

    pub fn set_attribute_base_rank(g: &Game<'_>, ped_handle: ScriptHandle, attr: i32, rank: i32) {
        let mut a = Args::new();
        a.handle(ped_handle).i32(attr).i32(rank);
        // SAFETY: ATTRIBUTE::SET_ATTRIBUTE_BASE_RANK(Ped, int, int) -> void
        let _ = unsafe { g.call_by_hash(NATIVE_SET_ATTRIBUTE_BASE_RANK, &a, 0) };
    }

    pub fn mark_vehicle_accessible_to_player(g: &Game<'_>, veh_handle: ScriptHandle) {
        let mut a = Args::new();
        a.handle(veh_handle).bool(false);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_IS_STOLEN, &a, 0) };

        let mut b = Args::new();
        b.handle(veh_handle).bool(true);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_HAS_BEEN_OWNED_BY_PLAYER, &b, 0) };

        let mut c = Args::new();
        c.handle(veh_handle).bool(true);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_IS_CONSIDERED_BY_PLAYER, &c, 0) };

        let mut d = Args::new();
        d.handle(veh_handle).bool(true);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_CAN_SAVE_IN_GARAGE, &d, 0) };

        let mut e = Args::new();
        e.handle(veh_handle).bool(false);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_NEEDS_TO_BE_HOTWIRED, &e, 0) };

        let mut f = Args::new();
        f.handle(veh_handle).i32(1); // VEHICLELOCK_UNLOCKED
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_DOORS_LOCKED, &f, 0) };

        let mut k = Args::new();
        k.handle(veh_handle).bool(false);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_DOORS_LOCKED_FOR_ALL_PLAYERS, &k, 0) };

        let mut m = Args::new();
        m.handle(veh_handle).bool(false);
        let _ = unsafe { g.call_by_hash(NATIVE_SET_VEHICLE_ALARM, &m, 0) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protagonist {
    Jason,
    Lucia,
}

impl Protagonist {
    fn model(self) -> Model {
        match self {
            Self::Jason => JASON_MODEL,
            Self::Lucia => LUCIA_MODEL,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Jason => "Jason",
            Self::Lucia => "Lucia",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Jason => "jason",
            Self::Lucia => "lucia",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Jason => Self::Lucia,
            Self::Lucia => Self::Jason,
        }
    }

    fn from_model(m: Model) -> Option<Self> {
        if m == JASON_MODEL {
            Some(Self::Jason)
        } else if m == LUCIA_MODEL {
            Some(Self::Lucia)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncSource {
    LastProtagonist,
    Jason,
    Lucia,
}

impl SyncSource {
    fn next(self) -> Self {
        match self {
            Self::LastProtagonist => Self::Jason,
            Self::Jason => Self::Lucia,
            Self::Lucia => Self::LastProtagonist,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::LastProtagonist => "Last Main Character",
            Self::Jason => "Jason",
            Self::Lucia => "Lucia",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::LastProtagonist => "last",
            Self::Jason => "jason",
            Self::Lucia => "lucia",
        }
    }

    fn from_key(s: &str) -> Self {
        match s {
            "jason" => Self::Jason,
            "lucia" => Self::Lucia,
            _ => Self::LastProtagonist,
        }
    }

    fn resolve(self, last: Protagonist) -> Protagonist {
        match self {
            Self::LastProtagonist => last,
            Self::Jason => Protagonist::Jason,
            Self::Lucia => Protagonist::Lucia,
        }
    }
}

#[derive(Clone)]
struct SavedVehicle {
    model: Model,
    label: String,
    tint: Option<(u8, u8, u8)>,
    custom_items: Vec<u32>,
    power_percent: Option<f32>,
    live_ref: Option<(usize, u32)>,
}

#[derive(Clone)]
struct ProtagonistSnapshot {
    captured: bool,
    wallet_cash: i64,
    bank_balance: i64,
    weapons: Vec<(Weapon, u32)>,
    armor_items: u32,
    max_health: i32,
    health: i32,
    attributes: Vec<(i32, i32)>,
    last_vehicle: Option<SavedVehicle>,
    // Deltas accumulated while playing as a pedestrian when this protagonist ped wasn't spawned.
    pending_wallet_delta: i64,
    pending_bank_delta: i64,
    pending_new_weapons: Vec<(Weapon, u32)>,
}

impl ProtagonistSnapshot {
    fn empty() -> Self {
        Self {
            captured: false,
            wallet_cash: 0,
            bank_balance: 0,
            weapons: Vec::new(),
            armor_items: 0,
            max_health: 200,
            health: 200,
            attributes: Vec::new(),
            last_vehicle: None,
            pending_wallet_delta: 0,
            pending_bank_delta: 0,
            pending_new_weapons: Vec::new(),
        }
    }
}

struct PedSession {
    ped_addr: usize,
    ped_slot: u32,
    source: Protagonist,
    synced_wallet: i64,
    synced_bank: i64,
    bank_slot_supported: bool,
    settle_ticks: u8,
    weapon_check_ticks: u8,
    known_weapons: Vec<Weapon>,
}

struct State {
    enabled: bool,
    sync_source: SyncSource,
    sync_money: bool,
    sync_weapons: bool,
    sync_stats: bool,
    last_protagonist: Protagonist,
    jason: ProtagonistSnapshot,
    lucia: ProtagonistSnapshot,
    ped_session: Option<PedSession>,
    protag_snapshot_ticks: u8,
}

impl State {
    fn new() -> Self {
        Self {
            enabled: true,
            sync_source: SyncSource::LastProtagonist,
            sync_money: true,
            sync_weapons: true,
            sync_stats: true,
            last_protagonist: Protagonist::Jason,
            jason: ProtagonistSnapshot::empty(),
            lucia: ProtagonistSnapshot::empty(),
            ped_session: None,
            protag_snapshot_ticks: 0,
        }
    }

    fn active_source(&self) -> Protagonist {
        self.sync_source.resolve(self.last_protagonist)
    }

    fn snap(&self, who: Protagonist) -> &ProtagonistSnapshot {
        match who {
            Protagonist::Jason => &self.jason,
            Protagonist::Lucia => &self.lucia,
        }
    }

    fn snap_mut(&mut self, who: Protagonist) -> &mut ProtagonistSnapshot {
        match who {
            Protagonist::Jason => &mut self.jason,
            Protagonist::Lucia => &mut self.lucia,
        }
    }

    fn load(&mut self, g: &Game<'_>) {
        let s = g.store();
        self.enabled = s.get_bool("ped_shared.enabled").unwrap_or(true);
        self.sync_money = s.get_bool("ped_shared.sync_money").unwrap_or(true);
        self.sync_weapons = s.get_bool("ped_shared.sync_weapons").unwrap_or(true);
        self.sync_stats = s.get_bool("ped_shared.sync_stats").unwrap_or(true);
        if let Some(src) = s.get("ped_shared.sync_source") {
            self.sync_source = SyncSource::from_key(&src);
        }
        if let Some(last) = s.get("ped_shared.last_protagonist") {
            if last == "lucia" {
                self.last_protagonist = Protagonist::Lucia;
            }
        }
        for who in [Protagonist::Jason, Protagonist::Lucia] {
            let k = who.key();
            if let Some(model_hash) = s
                .get(&format!("ped_shared.{k}.veh_model"))
                .and_then(|v| v.trim().parse::<u64>().ok())
            {
                if model_hash != 0 {
                    let label = s
                        .get(&format!("ped_shared.{k}.veh_label"))
                        .unwrap_or_else(|| String::from("Saved Vehicle"));
                    self.snap_mut(who).last_vehicle = Some(SavedVehicle {
                        model: Model::from_hash(model_hash),
                        label,
                        tint: None,
                        custom_items: Vec::new(),
                        power_percent: None,
                        live_ref: None,
                    });
                }
            }
        }
    }

    fn save(&self, g: &Game<'_>) {
        let s = g.store();
        let _ = s.set("ped_shared.enabled", self.enabled);
        let _ = s.set("ped_shared.sync_money", self.sync_money);
        let _ = s.set("ped_shared.sync_weapons", self.sync_weapons);
        let _ = s.set("ped_shared.sync_stats", self.sync_stats);
        let _ = s.set("ped_shared.sync_source", self.sync_source.key());
        let _ = s.set("ped_shared.last_protagonist", self.last_protagonist.key());
    }

    fn save_vehicle_to_store(&self, g: &Game<'_>, who: Protagonist) {
        if let Some(ref veh) = self.snap(who).last_vehicle {
            let s = g.store();
            let k = who.key();
            let _ = s.set(&format!("ped_shared.{k}.veh_model"), veh.model.hash());
            let _ = s.set(&format!("ped_shared.{k}.veh_label"), &veh.label);
        }
    }
}

fn format_dollars(amount: i64) -> String {
    let neg = amount < 0;
    let mut n = amount.unsigned_abs();
    if n == 0 {
        return String::from("$0");
    }
    let mut digits = Vec::new();
    let mut count = 0usize;
    while n > 0 {
        if count > 0 && count % 3 == 0 {
            digits.push(b',');
        }
        digits.push(b'0' + (n % 10) as u8);
        n /= 10;
        count += 1;
    }
    digits.reverse();
    let body = core::str::from_utf8(&digits).unwrap_or("0");
    if neg {
        format!("-${body}")
    } else {
        format!("${body}")
    }
}

fn vehicle_label(g: &Game<'_>, model: Model) -> String {
    let h = model.hash();
    for vm in g.vehicle_models() {
        if vm.model.hash() == h {
            return vm.label();
        }
    }
    format!("Vehicle {:#010x}", h as u32)
}

fn capture_vehicle(g: &Game<'_>, veh: &Vehicle<'_>) -> Option<SavedVehicle> {
    let model = veh.model().ok()?;
    let label = vehicle_label(g, model);
    let tint = veh.tint().ok();
    let custom_items = veh
        .custom_items()
        .ok()
        .map(|items| {
            items
                .into_iter()
                .filter(|it| it.installed)
                .map(|it| it.hash)
                .collect()
        })
        .unwrap_or_default();
    let power_percent = veh.power_percent().ok().filter(|p| p.abs() > 0.5);
    let live_ref = Some((veh.entity().address(), veh.entity().slot()));
    Some(SavedVehicle {
        model,
        label,
        tint,
        custom_items,
        power_percent,
        live_ref,
    })
}

/// Finds a live ped in the world matching `who` (Jason or Lucia), excluding the local player.
fn find_live_protagonist_ped<'g>(g: &'g Game<'g>, who: Protagonist) -> Option<Ped<'g>> {
    let target = who.model();
    let active_addr = g.player().ok().map(|p| p.entity().address()).unwrap_or(0);

    // 1. Check the game's secondary protagonist native first.
    if let Some(res) = unsafe { g.call_by_hash(engine::NATIVE_VI_GET_SECONDARY_PLAYER_PED, &Args::new(), 2) } {
        let h = res.handle();
        if let Ok(ent) = g.entity_from_handle(h) {
            if let Some(ped) = ent.as_ped() {
                if ped.entity().address() != active_addr && ped.model().ok() == Some(target) {
                    return Some(ped);
                }
            }
        }
    }

    // 2. Scan live ped pool (Game::set_player_model leaves the original protagonist ped nearby).
    for ped in g.peds() {
        if ped.entity().address() == active_addr {
            continue;
        }
        if ped.model().ok() == Some(target) {
            return Some(ped);
        }
    }
    None
}

/// Captures a protagonist ped's full asset snapshot (money, weapons, armor, health, attributes, vehicle).
fn snapshot_protagonist(
    g: &Game<'_>,
    ped: &Ped<'_>,
    snap: &mut ProtagonistSnapshot,
    full_scan: bool,
) -> bool {
    let mut vehicle_updated = false;

    if let Some(inv) = engine::inventory_for_ped_addr(ped.entity().address()) {
        snap.wallet_cash = engine::read_slot_balance(inv, engine::SLOT_WALLET_CASH);
        snap.bank_balance = engine::read_bank_balance(inv);
        snap.captured = true;
    }

    if let Ok(Some(veh)) = ped.vehicle() {
        let same_live = snap
            .last_vehicle
            .as_ref()
            .and_then(|v| v.live_ref)
            == Some((veh.entity().address(), veh.entity().slot()));
        if !same_live || full_scan {
            if let Some(sv) = capture_vehicle(g, &veh) {
                let model_changed = snap
                    .last_vehicle
                    .as_ref()
                    .map_or(true, |old| old.model != sv.model);
                snap.last_vehicle = Some(sv);
                vehicle_updated = model_changed;
            }
        }
    }

    if !full_scan && !snap.weapons.is_empty() {
        return vehicle_updated;
    }

    // Snapshot weapons & ammo.
    let mut weapons = Vec::new();
    for w in g.weapons() {
        if w.weapon == HANDS {
            continue;
        }
        if ped.has_weapon(w.weapon).unwrap_or(false) {
            let ammo = ped.ammo(w.weapon).unwrap_or(0);
            weapons.push((w.weapon, ammo));
        }
    }
    snap.weapons = weapons;

    // Snapshot body armor items, health, max health, and attributes.
    snap.armor_items = ped.item_count(Item::BODY_ARMOR).unwrap_or(0);
    if let Ok(mh) = ped.max_health() {
        if mh > 0 {
            snap.max_health = mh;
        }
    }
    if let Ok(hp) = ped.health() {
        if hp > 0 {
            snap.health = hp;
        }
    }
    if let Ok(h) = ped.entity().handle() {
        let mut attrs = Vec::with_capacity(SYNCED_ATTRIBUTES.len());
        for &attr in SYNCED_ATTRIBUTES {
            if let Some(rank) = engine::get_attribute_rank(g, h, attr) {
                if rank > 0 {
                    attrs.push((attr, rank));
                }
            }
        }
        snap.attributes = attrs;
    }

    snap.captured = true;
    vehicle_updated
}

/// Applies any pending deltas accumulated while playing as a pedestrian back to the protagonist.
fn flush_pending_to_protagonist(
    g: &Game<'_>,
    ped: &Ped<'_>,
    snap: &mut ProtagonistSnapshot,
    who: Protagonist,
) {
    if snap.pending_wallet_delta != 0 || snap.pending_bank_delta != 0 {
        if let Some(inv) = engine::inventory_for_ped_addr(ped.entity().address()) {
            if snap.pending_wallet_delta != 0 {
                let cur = engine::read_slot_balance(inv, engine::SLOT_WALLET_CASH);
                let target = cur.saturating_add(snap.pending_wallet_delta).max(0);
                if engine::set_slot_balance(inv, engine::SLOT_WALLET_CASH, target).is_ok() {
                    viper::log!(
                        "ped-shared-assets: flushed wallet delta {:+} to {} (now {})",
                        snap.pending_wallet_delta,
                        who.name(),
                        format_dollars(target)
                    );
                    snap.wallet_cash = target;
                    snap.pending_wallet_delta = 0;
                }
            }
            if snap.pending_bank_delta != 0 {
                let cur = engine::read_bank_balance(inv);
                let target = cur.saturating_add(snap.pending_bank_delta).max(0);
                if engine::set_bank_balance(inv, target).is_ok() {
                    viper::log!(
                        "ped-shared-assets: flushed bank delta {:+} to {} (now {})",
                        snap.pending_bank_delta,
                        who.name(),
                        format_dollars(target)
                    );
                    snap.bank_balance = target;
                    snap.pending_bank_delta = 0;
                }
            }
        }
    }

    if !snap.pending_new_weapons.is_empty() {
        let to_give = core::mem::take(&mut snap.pending_new_weapons);
        let mut granted = 0u32;
        for (w, ammo) in to_give {
            if !ped.has_weapon(w).unwrap_or(false) {
                if g.give_weapon(ped, w, ammo.max(1)).is_ok() {
                    granted += 1;
                }
            }
        }
        if granted > 0 {
            viper::log!(
                "ped-shared-assets: synced {granted} newly acquired weapon(s) back to {}",
                who.name()
            );
        }
    }
}

/// Copies all weapons & ammo from `weapons` onto the active player ped.
fn copy_weapons_to_player(g: &Game<'_>, weapons: &[(Weapon, u32)]) -> Result<u32> {
    let me = g.player()?;
    let mut given = 0u32;
    let mut ammo_fixups: Vec<(Weapon, u32)> = Vec::new();

    for &(w, ammo) in weapons {
        if w == HANDS {
            continue;
        }
        if !me.has_weapon(w).unwrap_or(false) {
            if me.give_weapon(w, ammo.max(1)).is_ok() {
                given += 1;
                if ammo > 0 {
                    ammo_fixups.push((w, ammo));
                }
            }
        } else if ammo > 0 {
            if me.ammo_type(w).ok().flatten().is_some() {
                let cur = me.ammo(w).unwrap_or(0);
                if cur < ammo {
                    let _ = me.set_ammo(w, ammo);
                }
            }
        }
    }

    if !ammo_fixups.is_empty() {
        let ped_addr = me.entity().address();
        let ped_slot = me.entity().slot();
        g.after(700, move |g| {
            let Ok(me) = g.player() else { return Ok(()) };
            if me.entity().address() != ped_addr || me.entity().slot() != ped_slot {
                return Ok(());
            }
            for &(w, ammo) in &ammo_fixups {
                if me.has_weapon(w).unwrap_or(false) && me.ammo_type(w).ok().flatten().is_some() {
                    let _ = me.set_ammo(w, ammo);
                }
            }
            Ok(())
        });
    }

    Ok(given)
}

/// Applies health, max health, armor items, and ped attributes from `snap` onto the active player.
fn apply_stats_to_player(g: &Game<'_>, snap: &ProtagonistSnapshot) -> Result<()> {
    let me = g.player()?;
    let target_max = snap.max_health.max(200);
    let actual_max = me.set_max_health(target_max).unwrap_or(target_max);
    let target_hp = snap.health.clamp(1, actual_max);
    let _ = me.set_health(target_hp);

    if snap.armor_items > 0 {
        let _ = me.set_item_count(Item::BODY_ARMOR, snap.armor_items);
    }

    if let Ok(h) = me.entity().handle() {
        for &(attr, rank) in &snap.attributes {
            engine::set_attribute_base_rank(g, h, attr, rank);
        }
    }
    Ok(())
}

/// Refreshes `source`'s snapshot from its live ped in the world if spawned, then mirrors
/// selected assets onto the active pedestrian player ped.
fn init_ped_session(
    g: &Game<'_>,
    state: &Rc<RefCell<State>>,
    notify: bool,
) -> Result<()> {
    let me = g.player()?;
    let ped_addr = me.entity().address();
    let ped_slot = me.entity().slot();

    let (source, sync_money, sync_weapons, sync_stats) = {
        let st = state.borrow();
        (st.active_source(), st.sync_money, st.sync_weapons, st.sync_stats)
    };

    // If the source protagonist ped is currently alive in the world, capture fresh live data from it.
    if let Some(protag_ped) = find_live_protagonist_ped(g, source) {
        let mut st = state.borrow_mut();
        let snap = st.snap_mut(source);
        snapshot_protagonist(g, &protag_ped, snap, true);
    }

    let snap = state.borrow().snap(source).clone();
    if !snap.captured {
        if notify {
            let _ = g.notify(&format!(
                "No snapshot for {} yet — switch to {} briefly first",
                source.name(),
                source.name()
            ));
        }
        return Ok(());
    }

    // 1. Mirror Wallet & Bank Balance.
    let mut synced_wallet = snap.wallet_cash;
    let mut synced_bank = snap.bank_balance;
    let mut bank_supported = true;

    if sync_money {
        if let Some(ped_inv) = engine::inventory_for_ped_addr(ped_addr) {
            if engine::set_slot_balance(ped_inv, engine::SLOT_WALLET_CASH, snap.wallet_cash).is_err() {
                synced_wallet = engine::read_slot_balance(ped_inv, engine::SLOT_WALLET_CASH);
            }
            if !engine::is_unified_currency(ped_inv) {
                if engine::set_bank_balance(ped_inv, snap.bank_balance).is_err() {
                    bank_supported = false;
                    synced_bank = engine::read_bank_balance(ped_inv);
                    viper::log!(
                        "ped-shared-assets: pedestrian inventory does not accept direct bank slot writes; syncing wallet cash ({}) and tracking {}'s bank ({}) in menu",
                        format_dollars(synced_wallet),
                        source.name(),
                        format_dollars(snap.bank_balance)
                    );
                }
            }
        }
    }

    // 2. Mirror Weapons & Ammo.
    let mut given_weapons = 0u32;
    if sync_weapons && !snap.weapons.is_empty() {
        given_weapons = copy_weapons_to_player(g, &snap.weapons).unwrap_or(0);
    }

    // 3. Mirror Max Health, Armor & Attributes.
    if sync_stats {
        let _ = apply_stats_to_player(g, &snap);
    }

    let known_weapons: Vec<Weapon> = snap.weapons.iter().map(|&(w, _)| w).collect();

    state.borrow_mut().ped_session = Some(PedSession {
        ped_addr,
        ped_slot,
        source,
        synced_wallet,
        synced_bank,
        bank_slot_supported: bank_supported,
        settle_ticks: SETTLE_TICKS,
        weapon_check_ticks: 0,
        known_weapons,
    });

    viper::log!(
        "ped-shared-assets: synced from {} -> ped (wallet={}, bank={}, bank_slot={}, weapons_given={}, max_hp={})",
        source.name(),
        format_dollars(snap.wallet_cash),
        format_dollars(snap.bank_balance),
        bank_supported,
        given_weapons,
        snap.max_health
    );

    if notify {
        let _ = g.notify(&format!(
            "Synced {}'s assets ({} wallet, {} bank, {} weapons)",
            source.name(),
            format_dollars(snap.wallet_cash),
            format_dollars(snap.bank_balance),
            snap.weapons.len()
        ));
    }
    Ok(())
}

/// Main 250ms background sync loop.
fn sync_tick(g: &Game<'_>, state: &Rc<RefCell<State>>) {
    let Ok(me) = g.player() else { return };
    let Ok(model) = me.model() else { return };

    // Case A: Active player is Jason or Lucia.
    if let Some(who) = Protagonist::from_model(model) {
        let mut vehicle_changed = false;
        {
            let mut st = state.borrow_mut();
            st.ped_session = None;
            st.last_protagonist = who;
            st.protag_snapshot_ticks = st.protag_snapshot_ticks.wrapping_add(1);
            let full_scan = st.protag_snapshot_ticks % 8 == 1 || !st.snap(who).captured;

            // Flush any pending deltas earned/spent while playing as a pedestrian.
            flush_pending_to_protagonist(g, &me, st.snap_mut(who), who);

            // Capture current protagonist assets.
            if snapshot_protagonist(g, &me, st.snap_mut(who), full_scan) {
                vehicle_changed = true;
            }
        }
        if vehicle_changed {
            state.borrow().save_vehicle_to_store(g, who);
        }
        return;
    }

    // Case B: Active player is a Pedestrian!
    let (enabled, sync_money, sync_weapons, desired_source) = {
        let st = state.borrow();
        (
            st.enabled,
            st.sync_money,
            st.sync_weapons,
            st.active_source(),
        )
    };
    if !enabled {
        return;
    }

    let ped_addr = me.entity().address();
    let ped_slot = me.entity().slot();

    let needs_init = {
        let st = state.borrow();
        match &st.ped_session {
            None => true,
            Some(sess) => {
                sess.ped_addr != ped_addr
                    || sess.ped_slot != ped_slot
                    || sess.source != desired_source
            }
        }
    };

    if needs_init {
        let _ = init_ped_session(g, state, false);
        return;
    }

    // Ongoing bidirectional sync while playing as the same pedestrian ped.
    let (settle_left, synced_wallet, synced_bank, bank_supported, check_weapons_now) = {
        let mut st = state.borrow_mut();
        let Some(sess) = st.ped_session.as_mut() else { return };
        if sess.settle_ticks > 0 {
            sess.settle_ticks -= 1;
            return;
        }
        sess.weapon_check_ticks = sess.weapon_check_ticks.wrapping_add(1);
        (
            0u8,
            sess.synced_wallet,
            sess.synced_bank,
            sess.bank_slot_supported,
            sess.weapon_check_ticks % 8 == 0,
        )
    };
    let _ = settle_left;

    // 1. Bidirectional cash & bank delta sync.
    if sync_money {
        if let Some(ped_inv) = engine::inventory_for_ped_addr(ped_addr) {
            let cur_wallet = engine::read_slot_balance(ped_inv, engine::SLOT_WALLET_CASH);
            let cur_bank = if bank_supported {
                engine::read_bank_balance(ped_inv)
            } else {
                synced_bank
            };

            let wallet_delta = cur_wallet - synced_wallet;
            let bank_delta = if bank_supported {
                cur_bank - synced_bank
            } else {
                0
            };

            if wallet_delta != 0 || bank_delta != 0 {
                let mut applied_wallet = false;
                let mut applied_bank = false;

                if let Some(protag_ped) = find_live_protagonist_ped(g, desired_source) {
                    if let Some(protag_inv) =
                        engine::inventory_for_ped_addr(protag_ped.entity().address())
                    {
                        if wallet_delta != 0 {
                            let p_cur =
                                engine::read_slot_balance(protag_inv, engine::SLOT_WALLET_CASH);
                            let p_target = p_cur.saturating_add(wallet_delta).max(0);
                            if engine::set_slot_balance(protag_inv, engine::SLOT_WALLET_CASH, p_target)
                                .is_ok()
                            {
                                applied_wallet = true;
                            }
                        }
                        if bank_delta != 0 {
                            let p_cur = engine::read_bank_balance(protag_inv);
                            let p_target = p_cur.saturating_add(bank_delta).max(0);
                            if engine::set_bank_balance(protag_inv, p_target).is_ok() {
                                applied_bank = true;
                            }
                        }
                    }
                }

                let mut st = state.borrow_mut();
                {
                    let snap = st.snap_mut(desired_source);
                    if wallet_delta != 0 {
                        snap.wallet_cash = snap.wallet_cash.saturating_add(wallet_delta).max(0);
                        if !applied_wallet {
                            snap.pending_wallet_delta =
                                snap.pending_wallet_delta.saturating_add(wallet_delta);
                        }
                    }
                    if bank_delta != 0 {
                        snap.bank_balance = snap.bank_balance.saturating_add(bank_delta).max(0);
                        if !applied_bank {
                            snap.pending_bank_delta =
                                snap.pending_bank_delta.saturating_add(bank_delta);
                        }
                    }
                }
                if let Some(sess) = st.ped_session.as_mut() {
                    sess.synced_wallet = cur_wallet;
                    if bank_supported {
                        sess.synced_bank = cur_bank;
                    }
                }
            }
        }
    }

    // 2. Reverse weapon sync: detect newly picked-up / purchased weapons on the pedestrian.
    if sync_weapons && check_weapons_now {
        let mut newly_acquired: Vec<(Weapon, u32)> = Vec::new();
        {
            let st = state.borrow();
            if let Some(sess) = &st.ped_session {
                for w in g.weapons() {
                    if w.weapon == HANDS || sess.known_weapons.contains(&w.weapon) {
                        continue;
                    }
                    if me.has_weapon(w.weapon).unwrap_or(false) {
                        let ammo = me.ammo(w.weapon).unwrap_or(0);
                        newly_acquired.push((w.weapon, ammo));
                    }
                }
            }
        }

        if !newly_acquired.is_empty() {
            let live_protag = find_live_protagonist_ped(g, desired_source);
            let mut st = state.borrow_mut();
            for &(w, ammo) in &newly_acquired {
                if let Some(sess) = st.ped_session.as_mut() {
                    if !sess.known_weapons.contains(&w) {
                        sess.known_weapons.push(w);
                    }
                }
                let snap = st.snap_mut(desired_source);
                if !snap.weapons.iter().any(|&(ew, _)| ew == w) {
                    snap.weapons.push((w, ammo));
                }
                let granted_live = live_protag
                    .as_ref()
                    .map(|p| g.give_weapon(p, w, ammo.max(1)).is_ok())
                    .unwrap_or(false);
                if !granted_live && !snap.pending_new_weapons.iter().any(|&(pw, _)| pw == w) {
                    snap.pending_new_weapons.push((w, ammo));
                }
            }
        }
    }
}

/// Brings the source protagonist's live vehicle or spawns a replica with saved customization.
fn summon_protagonist_vehicle(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<()> {
    let me = g.player()?;
    let (source, saved) = {
        let st = state.borrow();
        let src = st.active_source();
        if let Some(v) = st.snap(src).last_vehicle.clone() {
            (src, Some(v))
        } else {
            let alt = src.other();
            (alt, st.snap(alt).last_vehicle.clone())
        }
    };

    let Some(saved) = saved else {
        return g.notify(
            "No saved protagonist vehicle yet — drive a car as Jason/Lucia or use Save Current Vehicle",
        );
    };

    let spot = me.ahead(5.0)?;
    let heading = me.heading()?;

    // 1. If the exact live vehicle is still in the world, bring it directly!
    if let Some((ptr, slot)) = saved.live_ref {
        for v in g.vehicles() {
            if v.entity().address() == ptr && v.entity().slot() == slot {
                let _ = v.entity().set_position(spot);
                let _ = v.entity().set_heading(heading);
                if let Ok(h) = v.entity().handle() {
                    engine::mark_vehicle_accessible_to_player(g, h);
                }
                let _ = v.set_engine_on(true, true, false);
                viper::log!(
                    "ped-shared-assets: teleported live {}'s vehicle '{}'",
                    source.name(),
                    saved.label
                );
                return g.notify(&format!("Brought {}'s {}", source.name(), saved.label));
            }
        }
    }

    // 2. Otherwise spawn a fresh copy (returns Error::ModelStreaming cleanly if not loaded yet).
    let spawned = g.spawn_vehicle(saved.model, spot, heading)?;
    let new_addr = spawned.entity().address();
    let new_slot = spawned.entity().slot();

    if let Ok(h) = spawned.entity().handle() {
        engine::mark_vehicle_accessible_to_player(g, h);
    }

    // Update live_ref to the newly summoned vehicle.
    {
        let mut st = state.borrow_mut();
        if let Some(ref mut sv) = st.snap_mut(source).last_vehicle {
            sv.live_ref = Some((new_addr, new_slot));
        }
    }

    // Reapply saved paint tint, customisation items, and power tuning once the vehicle settles.
    let tint = saved.tint;
    let custom_items = saved.custom_items.clone();
    let power = saved.power_percent;
    if tint.is_some() || !custom_items.is_empty() || power.is_some() {
        g.after(450, move |g| {
            for v in g.vehicles() {
                if v.entity().address() == new_addr && v.entity().slot() == new_slot {
                    if let Ok(h) = v.entity().handle() {
                        engine::mark_vehicle_accessible_to_player(g, h);
                    }
                    if let Some((r, gr, b)) = tint {
                        let _ = v.set_tint(r, gr, b);
                    }
                    for &item in &custom_items {
                        let _ = v.add_custom_item(item);
                    }
                    if let Some(pct) = power {
                        let _ = v.set_power_percent(pct);
                    }
                    break;
                }
            }
            Ok(())
        });
    }

    viper::log!(
        "ped-shared-assets: spawned {}'s vehicle '{}'",
        source.name(),
        saved.label
    );
    g.notify(&format!("Summoned {}'s {}", source.name(), saved.label))
}

/// Saves the player's current (or nearest within 15m) vehicle for the active sync source.
fn save_current_vehicle(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<()> {
    let me = g.player()?;
    let veh = match me.vehicle()? {
        Some(v) => v,
        None => match g.nearest_vehicle(15.0) {
            Ok(v) => v,
            Err(_) => return g.notify("Get in or stand near a vehicle to save it"),
        },
    };
    let Some(sv) = capture_vehicle(g, &veh) else {
        return g.notify("Could not read vehicle details");
    };
    let label = sv.label.clone();
    let who = {
        let mut st = state.borrow_mut();
        let who = me
            .model()
            .ok()
            .and_then(Protagonist::from_model)
            .unwrap_or_else(|| st.active_source());
        st.snap_mut(who).last_vehicle = Some(sv);
        st.save_vehicle_to_store(g, who);
        who
    };
    g.notify(&format!("Saved {} as {}'s vehicle", label, who.name()))
}

struct SharedAssetsMenu {
    state: Rc<RefCell<State>>,
}

impl SharedAssetsMenu {
    fn build_main(&self, g: &Game<'_>) -> Page {
        let st = self.state.borrow();
        let source = st.active_source();
        let snap = st.snap(source);

        let cur_model = g.player().ok().and_then(|p| p.model().ok());
        let mode_str = match cur_model.and_then(Protagonist::from_model) {
            Some(who) => format!("Playing as {}", who.name()),
            None => format!("Pedestrian (from {})", source.name()),
        };

        let veh_detail = snap
            .last_vehicle
            .as_ref()
            .map(|v| v.label.clone())
            .or_else(|| {
                st.snap(source.other())
                    .last_vehicle
                    .as_ref()
                    .map(|v| format!("{} ({})", v.label, source.other().name()))
            })
            .unwrap_or_else(|| String::from("None saved"));

        let status_detail = if snap.captured {
            format!(
                "{} / {} | {} wpns",
                format_dollars(snap.wallet_cash),
                format_dollars(snap.bank_balance),
                snap.weapons.len()
            )
        } else {
            String::from("Waiting for protagonist")
        };

        let bank_note = match &st.ped_session {
            Some(sess) if !sess.bank_slot_supported => {
                " | Ped model lacks native bank container (wallet synced; bank tracked)"
            }
            _ => "",
        };

        let status_desc = format!(
            "{mode_str} | {} Wallet: {} | Bank: {} | Weapons: {} | Max HP: {}{bank_note}",
            source.name(),
            format_dollars(snap.wallet_cash),
            format_dollars(snap.bank_balance),
            snap.weapons.len(),
            snap.max_health
        );

        let source_detail = if st.sync_source == SyncSource::LastProtagonist {
            format!("Last ({})", source.name())
        } else {
            String::from(st.sync_source.label())
        };

        let rows = vec![
            Row::toggle("Share Assets as Pedestrian", st.enabled).description(
                "Master toggle: automatically mirror Jason/Lucia's money, weapons, and stats when playing as a pedestrian",
            ),
            Row::action("Sync Source")
                .detail(source_detail)
                .description(
                    "Choose which protagonist to share assets with: Last Main Character, Jason, or Lucia",
                ),
            Row::toggle("Sync Wallet & Bank Balance", st.sync_money).description(
                "Bidirectional cash & bank sync while playing as a pedestrian (spending/earning updates Jason/Lucia too)",
            ),
            Row::toggle("Sync Owned Weapons & Ammo", st.sync_weapons).description(
                "Automatically copies owned weapons & ammo onto the pedestrian on swap and syncs new pickups back",
            ),
            Row::toggle("Sync Max Health / Armor / Stats", st.sync_stats).description(
                "Copies max health, body armor items, and fitness/combat attribute ranks onto the pedestrian",
            ),
            Row::action("Copy Weapons Now")
                .detail(format!("{} weapon(s)", snap.weapons.len()))
                .description(
                    "Immediately copies all snapshotted weapons and ammo from the selected protagonist to your current ped",
                ),
            Row::action("Sync All Assets Now")
                .detail(source.name())
                .description(
                    "Immediately re-syncs wallet cash, bank balance, weapons, health, and stats from the selected protagonist",
                ),
            Row::action("Summon Last Protagonist Vehicle")
                .detail(veh_detail)
                .description(
                    "Brings or spawns the protagonist's last driven/saved vehicle (with paint & mods) and unlocks it for you",
                ),
            Row::action("Save Current Vehicle")
                .detail("Bookmark")
                .description(
                    "Saves your current (or nearest) vehicle as the selected protagonist's summonable vehicle",
                ),
            Row::action("Status")
                .detail(status_detail)
                .description(status_desc),
        ];

        Page::new(PAGE_MAIN, format!("Ped Shared Assets ({mode_str})"), rows)
    }

    fn refresh(&self, g: &Game<'_>, menu: &mut Menu) {
        let page = self.build_main(g);
        if let Some(p) = menu.page_mut() {
            p.set_rows(page.rows);
        }
    }
}

impl MenuHandler for SharedAssetsMenu {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        Ok(self.build_main(g))
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        match event {
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_MASTER,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.enabled = on;
                    if !on {
                        st.ped_session = None;
                    }
                    st.save(g);
                }
                if on {
                    if let Ok(me) = g.player() {
                        if me.model().ok().and_then(Protagonist::from_model).is_none() {
                            let _ = init_ped_session(g, &self.state, false);
                        }
                    }
                }
                let _ = g.notify(if on {
                    "Ped Shared Assets: ON"
                } else {
                    "Ped Shared Assets: OFF"
                });
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_SOURCE,
            } => {
                let label = {
                    let mut st = self.state.borrow_mut();
                    st.sync_source = st.sync_source.next();
                    st.ped_session = None;
                    st.save(g);
                    st.sync_source.label()
                };
                if let Ok(me) = g.player() {
                    if me.model().ok().and_then(Protagonist::from_model).is_none()
                        && self.state.borrow().enabled
                    {
                        let _ = init_ped_session(g, &self.state, false);
                    }
                }
                let _ = g.notify(&format!("Sync Source: {label}"));
                self.refresh(g, menu);
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_SYNC_MONEY,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.sync_money = on;
                    st.ped_session = None;
                    st.save(g);
                }
                let _ = g.notify(if on {
                    "Wallet & Bank Sync: ON"
                } else {
                    "Wallet & Bank Sync: OFF"
                });
                self.refresh(g, menu);
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_SYNC_WEAPONS,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.sync_weapons = on;
                    st.save(g);
                }
                let _ = g.notify(if on {
                    "Weapon & Ammo Sync: ON"
                } else {
                    "Weapon & Ammo Sync: OFF"
                });
                self.refresh(g, menu);
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_SYNC_STATS,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.sync_stats = on;
                    st.save(g);
                }
                let _ = g.notify(if on {
                    "Health / Armor / Stats Sync: ON"
                } else {
                    "Health / Armor / Stats Sync: OFF"
                });
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_COPY_WEAPONS,
            } => {
                let source = self.state.borrow().active_source();
                if let Some(protag_ped) = find_live_protagonist_ped(g, source) {
                    let mut st = self.state.borrow_mut();
                    snapshot_protagonist(g, &protag_ped, st.snap_mut(source), true);
                }
                let weapons = self.state.borrow().snap(source).weapons.clone();
                if weapons.is_empty() {
                    let _ = g.notify(&format!(
                        "No weapons snapshotted for {} yet",
                        source.name()
                    ));
                } else {
                    let n = copy_weapons_to_player(g, &weapons).unwrap_or(0);
                    let _ = g.notify(&format!(
                        "Copied {}'s weapons ({} newly added, {} total)",
                        source.name(),
                        n,
                        weapons.len()
                    ));
                }
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_SYNC_ALL_NOW,
            } => {
                self.state.borrow_mut().ped_session = None;
                let _ = init_ped_session(g, &self.state, true);
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_SUMMON_VEH,
            } => {
                match summon_protagonist_vehicle(g, &self.state) {
                    Ok(()) => {}
                    Err(Error::ModelStreaming) => {
                        let _ = g.notify("Loading vehicle model — press Summon again in a moment");
                    }
                    Err(e) => {
                        let _ = g.notify(&format!("Could not summon vehicle: {e}"));
                    }
                }
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_SAVE_VEH,
            } => {
                let _ = save_current_vehicle(g, &self.state);
                self.refresh(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_STATUS,
            } => {
                self.refresh(g, menu);
            }
            _ => {}
        }
        Ok(())
    }
}

fn register(m: &mut Mod) {
    m.author("VIper").description(
        "Share Jason and Lucia's money, bank balance, weapons & ammo, health/armor/stats, and vehicle when playing as a pedestrian.",
    );

    let state = Rc::new(RefCell::new(State::new()));

    let s_start = Rc::clone(&state);
    m.on_start(move |g| {
        s_start.borrow_mut().load(g);
        viper::log!("ped-shared-assets v0.1.0 ready");

        let tick_state = Rc::clone(&s_start);
        g.every(TICK_MS, move |g| {
            sync_tick(g, &tick_state);
            Ok(Flow::Continue)
        });
        Ok(())
    });

    let s_unload = Rc::clone(&state);
    m.on_unload(move |g| {
        s_unload.borrow().save(g);
        s_unload.borrow_mut().ped_session = None;
        Ok(())
    });

    // Standardized Mod Menu (launcher auto-assigns a free F5-F12 key).
    m.mod_menu(SharedAssetsMenu {
        state: Rc::clone(&state),
    });

    // Optional unbound actions for players who want direct hotkeys in Key Bindings.
    let s_toggle = Rc::clone(&state);
    m.unbound_action("toggle", move |g| {
        let on = {
            let mut st = s_toggle.borrow_mut();
            st.enabled = !st.enabled;
            if !st.enabled {
                st.ped_session = None;
            }
            st.save(g);
            st.enabled
        };
        g.notify(if on {
            "Ped Shared Assets: ON"
        } else {
            "Ped Shared Assets: OFF"
        })
    });

    let s_sync = Rc::clone(&state);
    m.unbound_action("sync_now", move |g| {
        s_sync.borrow_mut().ped_session = None;
        init_ped_session(g, &s_sync, true)
    });

    let s_weapons = Rc::clone(&state);
    m.unbound_action("copy_weapons", move |g| {
        let source = s_weapons.borrow().active_source();
        if let Some(protag_ped) = find_live_protagonist_ped(g, source) {
            let mut st = s_weapons.borrow_mut();
            snapshot_protagonist(g, &protag_ped, st.snap_mut(source), true);
        }
        let weapons = s_weapons.borrow().snap(source).weapons.clone();
        if weapons.is_empty() {
            return g.notify(&format!("No weapons snapshotted for {} yet", source.name()));
        }
        let n = copy_weapons_to_player(g, &weapons)?;
        g.notify(&format!(
            "Copied {}'s weapons ({n} newly added, {} total)",
            source.name(),
            weapons.len()
        ))
    });

    let s_summon = Rc::clone(&state);
    m.unbound_action("summon_vehicle", move |g| {
        summon_protagonist_vehicle(g, &s_summon)
    });

    let s_save_veh = Rc::clone(&state);
    m.unbound_action("save_vehicle", move |g| {
        save_current_vehicle(g, &s_save_veh)
    });
}
