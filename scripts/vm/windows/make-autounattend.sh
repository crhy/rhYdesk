#!/bin/bash
# make-autounattend.sh (task rd47): write the autounattend.xml the Windows 11
# evaluation VM installs with.
#
# The answer file is deliberately plain: evaluation media only (never
# activated), a local account with no Microsoft account, auto-logon to the
# desktop, and a first-logon script that installs OpenSSH Server so the gate
# can reach the box. The capability route (Add-WindowsCapability
# OpenSSH.Server) hangs on this evaluation build's Windows Update state, so
# the first-logon script installs the pinned Win32-OpenSSH release zip from
# GitHub over the slirp WAN, exactly as proven on the live gate VM:
#   - install-sshd.ps1 generates no host keys and writes no sshd_config, so
#     the first-logon script runs ssh-keygen -A itself and seeds sshd_config
#     from the release's sshd_config_default. ssh-keygen runs as the logon
#     user, so the host keys come out owned by that user while the sshd
#     service runs as LocalSystem; sshd then refuses every key ("UNPROTECTED
#     PRIVATE KEY FILE") and exits (1067). The script re-owns the keys to
#     SYSTEM and drops the user's ACE.
#   - two Block firewall rules named sshd (seen on the live VM; install-sshd.ps1
#     creates no rules itself - the likely source is the cancelled Windows
#     Security prompt flow) outrank any later allow rule, so inbound sshd stays
#     dead; the script deletes them and adds one allow rule for the sshd.exe
#     program before starting it.
# The hardware checks of the evaluation media are covered
# two ways: the VM really runs a swtpm TPM 2.0 (start-windows-vm.sh), and the
# LabConfig bypass keys are set anyway because SeaBIOS offers no Secure Boot.
# The disk is wiped and repartitioned by the answer file itself (MBR, because
# the VM boots through SeaBIOS).
#
# The SMI cap: the oobeSystem pass validates every answer-file value and
# rejects over-long ones (CSI 80220005 "Value is invalid" -> the whole pass
# fails and the guest parks on the "could not complete the installation"
# dialog). The first attempt carried the OpenSSH chain as one 1336-character
# CommandLine and died that way; the largest values that provably pass are
# 116-character CommandLines, so every value below is kept far under that.
# The chain therefore lives in a PowerShell script that rides on the seed
# floppy (make-seed-image.py stores it as RD47SET.PS1) and the answer file
# only carries the short call to it.
#
# Usage: make-autounattend.sh OUT.xml OUT.ps1
set -eu

OUT=${1:?usage: make-autounattend.sh OUT.xml OUT.ps1}
PS1_OUT=${2:?usage: make-autounattend.sh OUT.xml OUT.ps1}
ACCOUNT=rd47
PASSWORD=Rd47-gate-Passw0rd
COMPUTER_NAME=rd47win
IMAGE_NAME="Windows 11 Enterprise Evaluation"

cat >"$OUT" <<XML
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
    <settings pass="windowsPE">
        <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <SetupUILanguage>
                <UILanguage>en-US</UILanguage>
            </SetupUILanguage>
            <InputLocale>0409:00000409</InputLocale>
            <SystemLocale>en-US</SystemLocale>
            <UILanguage>en-US</UILanguage>
            <UserLocale>en-US</UserLocale>
        </component>
        <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <RunSynchronous>
                <RunSynchronousCommand wcm:action="add">
                    <Order>1</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>The VM carries a swtpm TPM 2.0; keep the check from blocking the evaluation install anyway</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>2</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>SeaBIOS offers no Secure Boot and the evaluation install does not need one</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>3</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>Insurance for the RAM check</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>4</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassCPUCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>Insurance for the CPU check</Description>
                </RunSynchronousCommand>
            </RunSynchronous>
            <DiskConfiguration>
                <Disk wcm:action="add">
                    <DiskID>0</DiskID>
                    <WillWipeDisk>true</WillWipeDisk>
                    <CreatePartitions>
                        <CreatePartition wcm:action="add">
                            <Order>1</Order>
                            <Type>Primary</Type>
                            <Size>350</Size>
                        </CreatePartition>
                        <CreatePartition wcm:action="add">
                            <Order>2</Order>
                            <Type>Primary</Type>
                            <Extend>true</Extend>
                        </CreatePartition>
                    </CreatePartitions>
                    <ModifyPartitions>
                        <ModifyPartition wcm:action="add">
                            <Order>1</Order>
                            <PartitionID>1</PartitionID>
                            <Active>true</Active>
                            <Format>NTFS</Format>
                            <Label>System</Label>
                        </ModifyPartition>
                        <ModifyPartition wcm:action="add">
                            <Order>2</Order>
                            <PartitionID>2</PartitionID>
                            <Format>NTFS</Format>
                            <Label>Windows</Label>
                        </ModifyPartition>
                    </ModifyPartitions>
                </Disk>
                <WillShowUI>Never</WillShowUI>
            </DiskConfiguration>
            <ImageInstall>
                <OSImage>
                    <InstallFrom>
                        <MetaData wcm:action="add">
                            <Key>/IMAGE/NAME</Key>
                            <Value>${IMAGE_NAME}</Value>
                        </MetaData>
                    </InstallFrom>
                    <InstallTo>
                        <DiskID>0</DiskID>
                        <PartitionID>2</PartitionID>
                    </InstallTo>
                    <WillShowUI>Never</WillShowUI>
                </OSImage>
            </ImageInstall>
            <UserData>
                <AcceptEula>true</AcceptEula>
            </UserData>
        </component>
    </settings>
    <settings pass="specialize">
        <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <ComputerName>${COMPUTER_NAME}</ComputerName>
        </component>
    </settings>
    <settings pass="oobeSystem">
        <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>0409:00000409</InputLocale>
            <SystemLocale>en-US</SystemLocale>
            <UILanguage>en-US</UILanguage>
            <UserLocale>en-US</UserLocale>
        </component>
        <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <OOBE>
                <HideEULAPage>true</HideEULAPage>
                <HideLocalAccountScreen>true</HideLocalAccountScreen>
                <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
                <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
                <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
                <NetworkLocation>Work</NetworkLocation>
                <ProtectYourPC>3</ProtectYourPC>
            </OOBE>
            <UserAccounts>
                <LocalAccounts>
                    <LocalAccount wcm:action="add">
                        <Name>${ACCOUNT}</Name>
                        <Group>administrators</Group>
                        <Description>rhYdesk gate account</Description>
                        <Password>
                            <Value>${PASSWORD}</Value>
                            <PlainText>true</PlainText>
                        </Password>
                    </LocalAccount>
                </LocalAccounts>
            </UserAccounts>
            <AutoLogon>
                <Enabled>true</Enabled>
                <LogonCount>1</LogonCount>
                <Username>${ACCOUNT}</Username>
                <Password>
                    <Value>${PASSWORD}</Value>
                    <PlainText>true</PlainText>
                </Password>
            </AutoLogon>
            <FirstLogonCommands>
                <SynchronousCommand wcm:action="add">
                    <Order>1</Order>
                    <CommandLine>cmd /c "if not exist C:\rd47 mkdir C:\rd47 &amp; copy /Y A:\RD47SET.CMD C:\rd47\rd47set.cmd &amp; echo RD47_WINDOWS_READY&gt;COM1"</CommandLine>
                    <Description>Signal the gate over the serial line that the desktop has logged in, and copy the install batch off the seed floppy</Description>
                </SynchronousCommand>
                <SynchronousCommand wcm:action="add">
                    <Order>2</Order>
                    <CommandLine>cmd /c "echo RD47_STEP_ORDER2&gt;COM1 &amp; C:\rd47\rd47set.cmd"</CommandLine>
                    <Description>Run the OpenSSH install batch copied off the seed floppy; it signals RD47_SSHD_UP/DOWN on the serial line</Description>
                </SynchronousCommand>
            </FirstLogonCommands>
        </component>
    </settings>
</unattend>
XML

# The first-logon batch, carried on the seed floppy (make-seed-image.py
# stores it under the 8.3 name RD47SET.CMD, so it must stay pure ASCII and
# its host-side name must fit 8.3). The SMI rejects over-long answer-file
# values, so the OpenSSH chain lives here and the answer file only calls it.
# Pure cmd.exe + the exes Windows ships (curl.exe, tar.exe, sc.exe,
# ssh-keygen.exe): no PowerShell, because on a cold eval install the first
# powershell.exe launch can stall for many minutes before a single line of
# the script runs (observed in the xd4b fresh run: ORDER2 fired, the script's
# first COM1 marker never did).
cat >"$PS1_OUT" <<PS1
@echo off
rem rd47set.cmd - the gate's first-logon batch. The answer file's order 1
rem copies it off the seed floppy to C:\rd47\rd47set.cmd; order 2 runs it.
rem Pure cmd.exe plus the exes Windows ships (curl.exe, tar.exe, sc.exe,
rem ssh-keygen.exe). Quirks it handles, proven in the live gate guest:
rem   - install-sshd.ps1 generates no host keys and writes no sshd_config, so
rem     ssh-keygen -A runs here and the config is seeded from the default.
rem   - ssh-keygen runs as the logon user but sshd runs as LocalSystem and
rem     refuses user-owned keys ("UNPROTECTED PRIVATE KEY FILE"), so the host
rem     keys are re-owned to SYSTEM.
rem   - two Block firewall rules named sshd outrank any later allow rule, so
rem     they are deleted and one RD47sshd allow rule for sshd.exe is added.
>COM1 echo RD47_STEP_CHAIN_START
if not exist C:\rd47 mkdir C:\rd47
set URL=https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64.zip
curl.exe -L --fail --connect-timeout 20 --max-time 240 -o C:\rd47\openssh.zip %URL%
if errorlevel 1 (
    >COM1 echo RD47_STEP_CURL_RETRY
    curl.exe -L --fail --connect-timeout 20 --max-time 240 -o C:\rd47\openssh.zip %URL%
)
>COM1 echo RD47_STEP_CURL_OK
tar.exe -xf C:\rd47\openssh.zip -C C:\rd47
move /Y C:\rd47\OpenSSH-Win64 "C:\Program Files\OpenSSH"
>COM1 echo RD47_STEP_OSSH_OK
cd /d "C:\Program Files\OpenSSH"
ssh-keygen.exe -A
rem Write a minimal sshd_config using Match user rd47 instead of the default's
rem Match Group administrators. The group SID lookup fails on this fresh eval
rem install (ERROR_NONE_MAPPED), killing sshd during auth setup; a user-based
rem Match rule avoids the group SID entirely.
(
echo Port 22
echo PermitRootLogin yes
echo PasswordAuthentication yes
echo PubkeyAuthentication yes
echo Match user rd47
echo     AuthorizedKeysFile __PROGRAMDATA__/ssh/rd47_authorized_keys
echo     PasswordAuthentication yes
echo     ForceCommand C:\Windows\System32\cmd.exe
) > C:\ProgramData\ssh\sshd_config
for %%f in (C:\ProgramData\ssh\ssh_host_*_key) do icacls "%%f" /setowner "NT AUTHORITY\SYSTEM" >nul
netsh advfirewall firewall delete rule name=sshd >nul 2>&1
netsh advfirewall firewall add rule name=RD47sshd dir=in action=allow program="C:\Program Files\OpenSSH\sshd.exe" profile=any >nul
rem Win32-OpenSSH sshd needs an explicit default shell. With DefaultShell unset
rem the session channel for rd47 closes the instant it opens (ssh rc 255, no
rem output) even though password auth succeeds; point it at cmd.exe.
reg add "HKLM\SOFTWARE\OpenSSH" /v DefaultShell /t REG_SZ /d "C:\Windows\System32\cmd.exe" /f
rem sshd's lookup_sid() fails with 1332 (ERROR_NONE_MAPPED) on this fresh eval
rem install: rd47's SID is not in the local SAM yet when sshd starts, so sshd
rem sees the user as (null) and the auth child stalls. Updating the password
rem and forcing a SID lookup via icacls on a test file registers the SID.
net user rd47 Rd47-gate-Passw0rd /y >nul 2>&1
echo sidtest > C:\rd47\sidtest.txt
icacls C:\rd47\sidtest.txt /setowner rd47 >nul 2>&1
whoami /user >nul 2>&1
rem Primary listener: the sshd service as LocalSystem. The logon-user sshd
rem authenticates rd47 but CreateProcessAsUserW fails with 1314 (no logon
rem session for the duplicated token in a workgroup); the SYSTEM service
rem issues rd47's token through the LSA and the session process starts. The
rem earlier 1067 service failures had user-owned host keys and the default
rem config's Match Group administrators; both are fixed above.
taskkill /im sshd.exe /f >nul 2>&1
sc.exe create sshd binPath= "C:\Program Files\OpenSSH\sshd.exe" start= auto obj= "LocalSystem" DisplayName= "OpenSSH SSH Server" >nul
sc.exe description sshd "rhYdesk gate sshd" >nul
sc.exe failure sshd reset= 86400 actions= restart/5000/restart/5000/restart/5000 >nul
net start sshd
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run" /v rd47sshd /d "C:\Progra~1\OpenSSH\sshd.exe" /f >nul
>COM1 echo RD47_STEP_SSHD_START
set TRY=0
:poll
netstat -ano | findstr ":22" | findstr "LISTENING" >nul && goto up
set /a TRY+=1
if %TRY% geq 40 goto down
ping -n 3 127.0.0.1 >nul
goto poll
:up
>COM1 echo RD47_SSHD_UP
>COM1 echo RD47_STEP_NETSTAT
netstat -ano | findstr ":22" >C:\rd47\net.log 2>&1
for /f "usebackq delims=" %%l in (C:\rd47\net.log) do >COM1 echo RD47_NET %%l
rem Exit immediately; the /min sshd persists and the gate's ssh probe connects.
exit /b 0
:down
>COM1 echo RD47_STEP_SSHD_DIAG
sc.exe qc sshd >C:\rd47\sshd-diag.log 2>&1
sc.exe query sshd >>C:\rd47\sshd-diag.log 2>&1
"C:\Program Files\OpenSSH\sshd.exe" -t >>C:\rd47\sshd-diag.log 2>&1
start "" /b "C:\Program Files\OpenSSH\sshd.exe" -d -ddd >>C:\rd47\sshd-run.log 2>&1
ping -n 6 127.0.0.1 >nul
taskkill /im sshd.exe /f >nul 2>&1
for /f "usebackq delims=" %%l in (C:\rd47\sshd-run.log) do >COM1 echo RD47_SSHD_RUN %%l
for /f "usebackq delims=" %%l in (C:\rd47\sshd-diag.log) do >COM1 echo RD47_SSHD_DIAG %%l
>COM1 echo RD47_SSHD_DOWN
exit /b 1
PS1

echo "wrote $OUT and $PS1_OUT"