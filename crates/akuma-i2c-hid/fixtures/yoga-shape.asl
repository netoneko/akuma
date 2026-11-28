/*
 * A hand-written SSDT in the shape of a Lenovo laptop's I2C-HID pad (not a
 * dump of any firmware): a touchscreen device before and after the pad, the
 * pad's _CRS a method concatenating an I2cSerialBusV2 and a GpioInt template,
 * _DSM returning the HID descriptor register. Rebuild: iasl yoga-shape.asl
 */
DefinitionBlock ("", "SSDT", 2, "AKUMA", "TPDSHAPE", 0x00000001)
{
    External (\_SB.I2CA, DeviceObj)
    External (\_SB.I2CB, DeviceObj)
    External (\_SB.GPIO, DeviceObj)
    Name (TPTY, One)

    Scope (\_SB.I2CB)
    {
        Device (TSC0)
        {
            Name (_HID, "GXTP7936")
            Name (_CID, "PNP0C50")
            Name (SBFB, ResourceTemplate ()
            {
                I2cSerialBusV2 (0x0014, ControllerInitiated, 0x00061A80,
                    AddressingMode7Bit, "\\_SB.I2CB",
                    0x00, ResourceConsumer, , Exclusive, )
            })
            Method (_CRS, 0, NotSerialized) { Return (SBFB) }
        }
    }

    Scope (\_SB.I2CA)
    {
        Device (TPD0)
        {
            Name (_ADR, One)
            Name (_HID, "SYNA2BA6")
            Name (_CID, "PNP0C50")
            Name (_UID, One)
            Name (_S0W, 0x03)
            Name (SBFB, ResourceTemplate ()
            {
                I2cSerialBusV2 (0x002C, ControllerInitiated, 0x00061A80,
                    AddressingMode7Bit, "\\_SB.I2CA",
                    0x00, ResourceConsumer, , Exclusive, )
            })
            Name (SBFE, ResourceTemplate ()
            {
                I2cSerialBusV2 (0x0015, ControllerInitiated, 0x00061A80,
                    AddressingMode7Bit, "\\_SB.I2CA",
                    0x00, ResourceConsumer, , Exclusive, )
            })
            Name (SBFG, ResourceTemplate ()
            {
                GpioInt (Level, ActiveLow, ExclusiveAndWake, PullNone, 0x0000,
                    "\\_SB.GPIO", 0x00, ResourceConsumer, ,)
                    { 0x0008 }
            })
            Method (_STA, 0, NotSerialized) { Return (0x0F) }
            Method (_CRS, 0, NotSerialized)
            {
                If ((TPTY == One))
                {
                    Return (ConcatenateResTemplate (SBFB, SBFG))
                }
                Return (ConcatenateResTemplate (SBFE, SBFG))
            }
            Method (_DSM, 4, Serialized)
            {
                If ((Arg0 == ToUUID ("3cdff6f7-4267-4555-ad05-b30a3d8938de")))
                {
                    If ((Arg2 == Zero))
                    {
                        If ((Arg1 == One)) { Return (Buffer (One) { 0x03 }) }
                    }
                    If ((Arg2 == One)) { Return (0x20) }
                }
                Return (Buffer (One) { 0x00 })
            }
        }

        Device (TSC1)
        {
            Name (_HID, "ELAN9008")
            Name (_CID, "PNP0C50")
            Name (SBFB, ResourceTemplate ()
            {
                I2cSerialBusV2 (0x0010, ControllerInitiated, 0x000F4240,
                    AddressingMode7Bit, "\\_SB.I2CA",
                    0x00, ResourceConsumer, , Exclusive, )
            })
            Method (_CRS, 0, NotSerialized) { Return (SBFB) }
        }
    }
}
