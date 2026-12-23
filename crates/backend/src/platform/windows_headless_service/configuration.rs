//! Only the installation settings missing from native PowerShell cmdlets.
//! New-Service owns service creation and credentials; this entry does not start
//! a host, select a profile, read application data or accept a password.

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NTSTATUS},
        Security::{
            Authentication::Identity::{
                LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights, LsaNtStatusToWinError,
                LsaOpenPolicy, POLICY_CREATE_ACCOUNT, POLICY_LOOKUP_NAMES,
            },
            LookupAccountNameW, PSID, SID_NAME_USE, SidTypeUser,
        },
        System::{
            Services::{
                ChangeServiceConfig2W, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW,
                SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_PRESHUTDOWN_INFO,
                SERVICE_PRESHUTDOWN_INFO, SERVICE_QUERY_CONFIG,
            },
            WindowsProgramming::{GetComputerNameW, MAX_COMPUTERNAME_LENGTH},
        },
    },
    core::{HSTRING, Owned, PCWSTR, PWSTR},
};

use super::STOP_TIMEOUT_MILLIS;

pub(crate) fn configure(name: &str) -> Result<()> {
    // SAFETY: each returned handle is owned here and closed exactly once by
    // windows::core::Owned using the SDK-provided Free implementation.
    let manager = unsafe { Owned::new(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)?) };
    let service = unsafe {
        Owned::new(OpenServiceW(
            *manager,
            &HSTRING::from(name),
            SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG,
        )?)
    };
    // Read the account from SCM; never grant a separately supplied identity.
    let account = service_account(*service)?;
    let sid_storage = account_sid(&account)?;
    let timeout = SERVICE_PRESHUTDOWN_INFO {
        dwPreshutdownTimeout: STOP_TIMEOUT_MILLIS,
    };
    // SAFETY: the selected info level exactly matches this live structure.
    unsafe {
        ChangeServiceConfig2W(
            *service,
            SERVICE_CONFIG_PRESHUTDOWN_INFO,
            Some((&timeout as *const SERVICE_PRESHUTDOWN_INFO).cast()),
        )
    }
    .context("Cannot set the Windows service preshutdown timeout")?;
    grant_service_logon(&sid_storage).context(
        "Shutdown timeout was configured, but the service account logon right was not; keep the service stopped and repair the reported policy error",
    )?;
    println!("Windows service configured. Start it with Start-Service, then query business readiness with lianyinctl.");
    Ok(())
}

fn service_account(service: SC_HANDLE) -> Result<String> {
    let mut needed = 0;
    // SAFETY: the initial call requests the required buffer size only.
    let sizing = unsafe { QueryServiceConfigW(service, None, 0, &mut needed) };
    if sizing.as_ref().err().map(|error| error.code()) != Some(ERROR_INSUFFICIENT_BUFFER.to_hresult()) {
        sizing.context("Cannot size the Windows service configuration")?;
        bail!("Windows service configuration returned no account buffer");
    }
    // usize storage gives the pointer-bearing SDK structure its alignment.
    let mut storage = vec![0_usize; (needed as usize).div_ceil(size_of::<usize>())];
    let config = storage.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    // SAFETY: the allocation has the requested byte capacity and alignment;
    // SCM fills the structure and its strings within this live allocation.
    unsafe { QueryServiceConfigW(service, Some(config), needed, &mut needed) }
        .context("Cannot read the Windows service configuration")?;
    unsafe { (*config).lpServiceStartName.to_string() }.context("Windows service account name is not valid UTF-16")
}

fn account_sid(account: &str) -> Result<Vec<u32>> {
    // SCM canonicalizes local users to .\user, which LookupAccountNameW
    // does not resolve. Preserve the local authority explicitly instead of
    // falling back to an unqualified name (which could search a domain).
    let qualified;
    let account = if let Some(user) = account.strip_prefix(".\\") {
        let mut computer = [0_u16; MAX_COMPUTERNAME_LENGTH as usize + 1];
        let mut length = computer.len() as u32;
        // SAFETY: the writable buffer includes the API's maximum name length
        // and terminator; length supplies its capacity and receives its size.
        unsafe { GetComputerNameW(Some(PWSTR(computer.as_mut_ptr())), &mut length) }
            .context("Cannot resolve the local Windows service account authority")?;
        let computer =
            String::from_utf16(&computer[..length as usize]).context("Windows computer name is not valid UTF-16")?;
        qualified = format!("{computer}\\{user}");
        qualified.as_str()
    } else {
        account
    };
    let account = HSTRING::from(account);
    let (mut sid_bytes, mut domain_chars) = (0, 0);
    let mut kind = SID_NAME_USE::default();
    // SAFETY: null output buffers query the required lengths only.
    let sizing = unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            &account,
            None,
            &mut sid_bytes,
            None,
            &mut domain_chars,
            &mut kind,
        )
    };
    if sizing.as_ref().err().map(|error| error.code()) != Some(ERROR_INSUFFICIENT_BUFFER.to_hresult()) {
        sizing.context("Cannot resolve the configured service account")?;
        bail!("Windows account lookup returned no SID buffer");
    }
    // SID requires DWORD alignment. Both buffers outlive the synchronous call.
    let mut sid = vec![0_u32; (sid_bytes as usize).div_ceil(size_of::<u32>())];
    let mut domain = vec![0_u16; domain_chars as usize];
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            &account,
            Some(PSID(sid.as_mut_ptr().cast())),
            &mut sid_bytes,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_chars,
            &mut kind,
        )
    }
    .context("Cannot resolve the configured service account")?;
    if kind != SidTypeUser {
        bail!("Configure the service with the same user account that will run lianyinctl");
    }
    Ok(sid)
}

fn grant_service_logon(sid: &[u32]) -> Result<()> {
    let attributes = LSA_OBJECT_ATTRIBUTES {
        Length: size_of::<LSA_OBJECT_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    let mut handle = LSA_HANDLE::default();
    // SAFETY: the local policy is opened with just the rights needed to add
    // an account-right entry. The output handle is initialized before use.
    lsa_result(unsafe {
        LsaOpenPolicy(
            None,
            &attributes,
            (POLICY_LOOKUP_NAMES | POLICY_CREATE_ACCOUNT) as u32,
            &mut handle,
        )
    })?;
    let policy = unsafe { Owned::new(handle) };
    let mut right_utf16: Vec<u16> = "SeServiceLogonRight".encode_utf16().chain(Some(0)).collect();
    let right = LSA_UNICODE_STRING {
        Length: ((right_utf16.len() - 1) * 2) as u16,
        MaximumLength: (right_utf16.len() * 2) as u16,
        Buffer: PWSTR(right_utf16.as_mut_ptr()),
    };
    // SAFETY: the SID was returned by LookupAccountNameW, the UTF-16 right is
    // live for this call, and the API only reads both. Existing rights remain.
    lsa_result(unsafe { LsaAddAccountRights(*policy, PSID(sid.as_ptr().cast_mut().cast()), &[right]) })
}

fn lsa_result(status: NTSTATUS) -> Result<()> {
    if status.0 == 0 {
        Ok(())
    } else {
        // SAFETY: the conversion reads a status value and has no side effects.
        Err(std::io::Error::from_raw_os_error(unsafe { LsaNtStatusToWinError(status) } as i32).into())
    }
}
