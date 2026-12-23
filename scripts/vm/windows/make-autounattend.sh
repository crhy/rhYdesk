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
                    <CommandLine>cmd /c "if not exist C:\rd47 mkdir C:\rd47 &amp; echo RD47_WINDOWS_READY&gt;COM1"</CommandLine>
                    <Description>Signal the gate over the serial line that the desktop has logged in</Description>
                </SynchronousCommand>
                <SynchronousCommand wcm:action="add">
                    <Order>2</Order>
                    <CommandLine>cmd /c "echo RD47_STEP_ORDER2&gt;COM1 &amp; powershell -NoProfile -ExecutionPolicy Bypass -File A:\RD47SET.PS1"</CommandLine>
                    <Description>Run the OpenSSH install script that rides on the seed floppy</Description>
                </SynchronousCommand>
                <SynchronousCommand wcm:action="add">
                    <Order>3</Order>
                    <CommandLine>powershell -NoProfile -Command "for(\$i=0;\$i -lt 60;\$i++){if((Get-Service sshd -ErrorAction SilentlyContinue).Status -eq 'Running'){Set-Content -Path COM1 -Value 'RD47_SSHD_UP';exit 0};Start-Sleep 5};Set-Content -Path COM1 -Value 'RD47_SSHD_DOWN'"</CommandLine>
                    <Description>Signal the gate over the serial line whether sshd ended up running (polls up to 5 min)</Description>
                </SynchronousCommand>
            </FirstLogonCommands>
        </component>
    </settings>
</unattend>
XML

# The first-logon script, carried on the seed floppy (make-seed-image.py
# stores it under the 8.3 name RD47SET.PS1, so it must stay pure ASCII and
# its host-side name must fit 8.3). The SMI rejects over-long answer-file
# values, so the chain that used to be one 1336-character CommandLine lives
# here and the answer file only calls it. Pure PowerShell 5.1, no modules.
cat >"$PS1_OUT" <<PS1
# rd47set.ps1 - the gate's first-logon script, run by the answer file's
# FirstLogonCommands as 'powershell -File A:\rd47set.ps1' from the seed
# floppy. The OpenSSH chain, proven in the live gate guest:
#   - install-sshd.ps1 generates no host keys and writes no sshd_config, so
#     ssh-keygen -A runs here and the config is seeded from sshd_config_default.
#   - ssh-keygen runs as the logon user but sshd runs as LocalSystem and
#     refuses user-owned keys ("UNPROTECTED PRIVATE KEY FILE"), so the host
#     keys are re-owned to SYSTEM and the user's ACE is dropped.
#   - two Block firewall rules named sshd outrank any later allow rule, so
#     they are deleted and one RD47sshd allow rule for sshd.exe is added.
\$ErrorActionPreference = 'Stop'
Start-Transcript -Path C:\rd47\firstlogon.log
echo RD47_STEP_CHAIN_START > COM1
try {
    # slirp hands the guest its DHCP DNS; if that resolver blackholes, curl
    # hangs before a single byte. Point the live adapter at public DNS first
    # (slirp NATs it out through the host), keeping the slirp one as backup.
    \$if = Get-NetAdapter | Where-Object Status -eq 'Up' | Select-Object -First 1
    if (\$if) { Set-DnsClientServerAddress -InterfaceIndex \$if.InterfaceIndex -ServerAddresses '1.1.1.1','10.0.2.3' }
    \$url = 'https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64.zip'
    echo RD47_STEP_CURL_START > COM1
    \$ok = \$false
    for (\$a = 1; \$a -le 2 -and -not \$ok; \$a++) {
        curl.exe -L --fail --connect-timeout 20 --max-time 240 -o C:\rd47\openssh.zip \$url
        if (\$LASTEXITCODE -eq 0) { \$ok = \$true }
    }
    if (-not \$ok) {
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 240 -Uri \$url -OutFile C:\rd47\openssh.zip
    }
    echo RD47_STEP_CURL_OK > COM1
    Expand-Archive -Path C:\rd47\openssh.zip -DestinationPath C:\rd47\ossh -Force
    Move-Item -Path C:\rd47\ossh\OpenSSH-Win64 -Destination 'C:\Program Files\OpenSSH'
    & 'C:\Program Files\OpenSSH\install-sshd.ps1'
    echo RD47_STEP_OSSH_OK > COM1
    New-Item -ItemType Directory -Force -Path 'C:\ProgramData\ssh' | Out-Null
    & 'C:\Program Files\OpenSSH\ssh-keygen.exe' -A
    if (-not (Test-Path 'C:\ProgramData\ssh\sshd_config')) {
        Copy-Item 'C:\Program Files\OpenSSH\sshd_config_default' 'C:\ProgramData\ssh\sshd_config'
    }
    Get-ChildItem 'C:\ProgramData\ssh\ssh_host_*_key' | ForEach-Object {
        icacls \$_.FullName /setowner 'NT AUTHORITY\SYSTEM' | Out-Null
        icacls \$_.FullName /remove '${COMPUTER_NAME^^}\\${ACCOUNT}' | Out-Null
    }
    Add-Content -Path C:\ProgramData\ssh\sshd_config -Value 'PasswordAuthentication yes'
    echo RD47_STEP_KEYS_OK > COM1
    netsh advfirewall firewall delete rule name=sshd | Out-Null
    netsh advfirewall firewall add rule name=RD47sshd dir=in action=allow program='C:\Program Files\OpenSSH\sshd.exe' profile=any | Out-Null
    Set-Service sshd -StartupType Automatic
    Start-Service sshd
    echo RD47_STEP_SSHD_START > COM1
    echo "RD47_STEP_SSHD_STATE=\$((Get-Service sshd).Status)" > COM1
} catch {
    echo "RD47_STEP_ERROR \$_" > COM1
    "FIRSTLOGON ERROR: \$_" | Out-File -FilePath C:\rd47\firstlogon-error.log -Append
}
Stop-Transcript
PS1

echo "wrote $OUT and $PS1_OUT"