import { MercatorCoordinate } from 'maplibre-gl'
import type { Position } from 'geojson'
import type { Frame, Point } from '../core/types'

export class MercatorFrame implements Frame {
  origin: MercatorCoordinate
  unit: number
  constructor(lng: number, lat: number) {
    this.origin = MercatorCoordinate.fromLngLat([lng, lat])
    this.unit = this.origin.meterInMercatorCoordinateUnits()
  }
  point = ([lng, lat]: Position): Point => {
    const p = MercatorCoordinate.fromLngLat([lng, lat])
    return [(p.x - this.origin.x) / this.unit, (this.origin.y - p.y) / this.unit]
  }
}
