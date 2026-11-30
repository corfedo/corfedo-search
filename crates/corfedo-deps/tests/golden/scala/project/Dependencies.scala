import sbt.*

object Dependencies {
  private val nettyVersion = "4.2.20.Final"
  private val nettyHttp = "io.netty" % "netty-codec-http" % nettyVersion
  private val nettyBuffer = nettyHttp.withName("netty-buffer")
  private val slf4jApi = "org.slf4j" % "slf4j-api" % "2.0.20"
  private val julToSlf4j = "org.slf4j" % "jul-to-slf4j" % slf4jApi.revision
  private val scalaTest = "org.scalatest" %% "scalatest" % "3.2.20" % Test
  private val sparkCore = "org.apache.spark" %% "spark-core" % Versions.spark % Provided

  val coreDependencies = Seq(nettyHttp, nettyBuffer, slf4jApi, julToSlf4j, scalaTest, sparkCore)
}
