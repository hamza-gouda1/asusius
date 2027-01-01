// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use asusius_core::models::{GpuAction, GpuBackend, GpuMode};
use asusius_core::AsusiusError;
use asusius_sys::dbus::{
    decode_cardwire_status, select_gpu_backend, DbusTransport, MockDbusTransport, CARDWIRE_BUS,
};

#[test]
fn gpu_backend_selection_prefers_cardwire_then_sysfs() {
    assert_eq!(select_gpu_backend(true, true), Some(GpuBackend::Cardwire));
    assert_eq!(select_gpu_backend(true, false), Some(GpuBackend::Cardwire));
    assert_eq!(select_gpu_backend(false, true), Some(GpuBackend::Sysfs));
    assert_eq!(select_gpu_backend(false, false), None);
}

#[test]
fn decode_cardwire_status_maps_modes_and_skips_unknown() {
    let st = decode_cardwire_status(3, vec![0, 1, 99, 3], Some("active".into())).unwrap();
    assert_eq!(st.backend, GpuBackend::Cardwire);
    assert_eq!(st.mode, GpuMode::Smart);
    assert_eq!(
        st.supported,
        vec![GpuMode::Integrated, GpuMode::Hybrid, GpuMode::Smart]
    );
    assert_eq!(st.pending_mode, None);
    assert_eq!(st.pending_action, None);
    assert_eq!(st.dgpu_power.as_deref(), Some("active"));

    let empty = decode_cardwire_status(0, vec![0, 1, 2], Some("   ".into())).unwrap();
    assert_eq!(empty.mode, GpuMode::Integrated);
    assert_eq!(empty.dgpu_power, None);

    assert!(decode_cardwire_status(4, vec![0, 1], None).is_err());
}

#[tokio::test]
async fn mock_uses_cardwire_and_reports_absent_when_unowned() {
    let mock = MockDbusTransport::with_cardwire();

    let st = mock.get_gpu_status().await.unwrap();
    assert_eq!(st.backend, GpuBackend::Cardwire);
    assert_eq!(st.mode, GpuMode::Hybrid);

    let act = mock.set_gpu_mode(GpuMode::Smart).await.unwrap();
    assert_eq!(act, GpuAction::Nothing);
    let after = mock.get_gpu_status().await.unwrap();
    assert_eq!(after.mode, GpuMode::Smart);
    assert_eq!(after.pending_mode, None);
    assert_eq!(after.pending_action, None);

    let err = mock.set_gpu_mode(GpuMode::AsusMuxDgpu).await.unwrap_err();
    assert!(matches!(err, AsusiusError::Validation(_)));

    mock.owners
        .lock()
        .unwrap()
        .insert(CARDWIRE_BUS.into(), false);
    assert!(matches!(
        mock.get_gpu_status().await.unwrap_err(),
        AsusiusError::BackendUnavailable(_)
    ));
    assert!(matches!(
        mock.set_gpu_mode(GpuMode::Hybrid).await.unwrap_err(),
        AsusiusError::BackendUnavailable(_)
    ));
}
